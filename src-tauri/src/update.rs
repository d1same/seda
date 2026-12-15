//! In-app updates from the GitHub releases. Every update is signed with Seda's private key; the
//! updater refuses anything whose signature doesn't match the public key in tauri.conf.json, so
//! not even someone with access to the GitHub account could push a fake update.
use parking_lot::Mutex;
use serde::Serialize;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tauri_plugin_updater::UpdaterExt;

#[derive(Serialize, Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: String,
}

/// The newest version found by the last check (shown in the sidebar until installed).
static AVAILABLE: Mutex<Option<UpdateInfo>> = Mutex::new(None);

pub fn available() -> Option<UpdateInfo> {
    AVAILABLE.lock().clone()
}

fn updater(app: &AppHandle, on_before_exit: Option<Box<dyn Fn() + Send + Sync>>) -> Result<tauri_plugin_updater::Updater, String> {
    let mut b = app.updater_builder();
    if let Some(cb) = on_before_exit {
        b = b.on_before_exit(cb);
    }
    // Test builds can point at a test release instead of the real one.
    #[cfg(feature = "test-hooks")]
    if let Ok(url) = std::env::var("SEDA_UPDATE_URL") {
        b = b.endpoints(vec![url.parse().map_err(|e| format!("{e}"))?]).map_err(|e| e.to_string())?;
    }
    b.build().map_err(|e| e.to_string())
}

/// True when Seda is built for or running inside a Microsoft Store (MSIX) package, where
/// updates are delivered automatically by the Store instead of GitHub Releases.
pub fn is_store_managed() -> bool {
    if cfg!(feature = "store") {
        return true;
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentPackageFullName(package_full_name_length: *mut u32, package_full_name: *mut u16) -> i32;
        }
        const APPMODEL_ERROR_NO_PACKAGE: i32 = 15700;
        let mut len: u32 = 0;
        let rc = unsafe { GetCurrentPackageFullName(&mut len, std::ptr::null_mut()) };
        return rc != APPMODEL_ERROR_NO_PACKAGE;
    }
    #[cfg(not(windows))]
    false
}

/// Ask GitHub whether there's a newer version. Never downloads anything by itself.
pub async fn check(app: &AppHandle) -> Result<Option<UpdateInfo>, String> {
    if is_store_managed() {
        return Ok(None);
    }
    let found = updater(app, None)?.check().await.map_err(|e| e.to_string())?;
    let info = found.map(|u| UpdateInfo { version: u.version.clone(), notes: u.body.clone().unwrap_or_default() });
    if let Some(i) = &info {
        crate::log::log(format!("update available: {}", i.version));
        let _ = app.emit("update-available", i);
    }
    *AVAILABLE.lock() = info.clone();
    Ok(info)
}

/// Check now, and again every 6 hours while Seda runs.
pub fn spawn_checker(app: AppHandle) {
    if is_store_managed() {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(20)); // let the models load first
        loop {
            if let Err(e) = tauri::async_runtime::block_on(check(&app)) {
                crate::log::log(format!("update check failed: {e}"));
            }
            std::thread::sleep(Duration::from_secs(6 * 3600));
        }
    });
}

/// Download, verify the signature, install and restart. Progress goes out as "update-progress".
pub async fn install(app: &AppHandle) -> Result<(), String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static INSTALLING: AtomicBool = AtomicBool::new(false);
    if is_store_managed() {
        return Err("Updates for this edition are delivered automatically through the Microsoft Store.".into());
    }
    if INSTALLING.swap(true, Ordering::SeqCst) {
        return Err("An update is already installing.".into());
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            INSTALLING.store(false, Ordering::SeqCst);
        }
    }
    let _reset = Reset;
    let before_exit = app.clone();
    let Some(update) = updater(
        app,
        Some(Box::new(move || {
            crate::graceful_shutdown_for_exit(&before_exit);
        })),
    )?
    .check()
    .await
    .map_err(|e| e.to_string())?
    else {
        return Err("Seda is already up to date".into());
    };
    #[cfg(not(feature = "test-hooks"))]
    if update.download_url.scheme() != "https" {
        return Err("Update download URL must use HTTPS.".into());
    }
    if let Some(expected) = AVAILABLE.lock().as_ref() {
        if expected.version != update.version {
            return Err(format!(
                "Update version changed from {} to {} — click Check again before installing.",
                expected.version, update.version
            ));
        }
    }
    crate::log::log(format!("installing update {}", update.version));
    let progress = app.clone();
    let mut done = 0u64;
    update
        .download_and_install(
            move |chunk, total| {
                done += chunk as u64;
                let _ = progress.emit("update-progress", serde_json::json!({ "done": done, "total": total }));
            },
            || {},
        )
        .await
        .map_err(|e| e.to_string())?;
    // On Windows the installer takes over from here and starts the new version when it's done.
    app.restart();
}
