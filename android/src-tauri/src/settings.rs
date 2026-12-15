use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

static DATA_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
static NATIVE_LIB_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
static RAM_GB: RwLock<f32> = RwLock::new(8.0);
static DEVICE_NAME: RwLock<String> = RwLock::new(String::new());

pub fn configure_android(data: PathBuf, native_lib: PathBuf, ram_gb: f32, device: String) {
    let _ = std::fs::create_dir_all(&data);
    let _ = std::fs::create_dir_all(data.join("models"));
    *DATA_DIR.write() = Some(data);
    *NATIVE_LIB_DIR.write() = Some(native_lib);
    if ram_gb > 0.5 {
        *RAM_GB.write() = ram_gb;
    }
    if !device.trim().is_empty() {
        *DEVICE_NAME.write() = device;
    }
}

pub fn data_dir() -> PathBuf {
    if let Some(d) = DATA_DIR.read().clone() {
        let _ = std::fs::create_dir_all(&d);
        return d;
    }
    let fallback = std::env::temp_dir().join("seda-android");
    let _ = std::fs::create_dir_all(&fallback);
    fallback
}

pub fn native_lib_dir() -> Option<PathBuf> {
    NATIVE_LIB_DIR.read().clone()
}

pub fn ram_gb() -> f32 {
    *RAM_GB.read()
}

pub fn device_name() -> String {
    DEVICE_NAME.read().clone()
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub language: String, // "auto" | "en" | "fa" | ...
    pub speech_mode: String, // "fast" (181 MB, recommended for phones) | "accurate" (548 MB)
    pub user_name: String,
    pub cleanup: bool,
    pub whisper_model: String,
    pub llm_model: String,
    pub default_template: String, // "" (auto) | "phone_call" | ...
    pub auto_import_calls: bool,
    pub onboarded: bool,
    pub templates: Vec<crate::templates::Template>,
    #[serde(default)]
    pub sync_enabled: bool,
    #[serde(default)]
    pub sync_client_id: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            speech_mode: String::new(),
            user_name: String::new(),
            cleanup: true,
            whisper_model: String::new(),
            llm_model: String::new(),
            default_template: "phone_call".into(),
            auto_import_calls: true,
            onboarded: false,
            templates: Vec::new(),
            sync_enabled: false,
            sync_client_id: String::new(),
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        let path = data_dir().join("settings.json");
        let Ok(raw) = std::fs::read_to_string(&path) else { return Self::default() };
        match serde_json::from_str(&raw) {
            Ok(s) => s,
            Err(e) => {
                crate::log::log(format!("settings.json corrupt ({e}); backing up and resetting to defaults"));
                let _ = std::fs::copy(&path, path.with_extension("json.corrupt"));
                Self::default()
            }
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        use std::io::Write;
        let path = data_dir().join("settings.json");
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(self)?;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }
}
