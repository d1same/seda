mod asr;
mod audio;
mod export;
mod llm;
mod log;
mod meeting;
mod search;
mod settings;
mod setup;
mod smart;
mod store;
mod sync;
mod templates;
mod update;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use settings::Settings;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use store::Store;
use tauri::{AppHandle, Emitter, Manager, State};

const AI_BUSY: &str = "Seda is writing notes right now. Try again in a moment.";

#[derive(Serialize, Clone, Default)]
pub struct Status {
    pub asr: String, // "loading" | "ready" | "error" | "off"
    pub asr_error: Option<String>,
    pub llm: String,
    pub llm_error: Option<String>,
}

pub struct Core {
    app: AppHandle,
    settings: RwLock<Settings>,
    settings_lock: Mutex<()>,
    store: RwLock<Option<Store>>,
    asr: RwLock<Option<asr::Asr>>,
    asr_gen: AtomicU64,
    transcribe_lock: Mutex<()>,
    /// Meeting IDs currently being transcribed so startup recovery never races an active import.
    active_imports: Mutex<HashSet<i64>>,
    /// Per-meeting monotonic generation so overlapping note writes/rebuilds never clobber newer writes.
    note_gen: Mutex<HashMap<i64, u64>>,
    llm: Mutex<Option<llm::Llm>>,
    llm_idle_gen: AtomicU64,
    status: Mutex<Status>,
    init_lock: Mutex<()>,
    initialized: AtomicBool,
    downloading_setup: AtomicBool,
    downloading_update: AtomicBool,
    compact_gen: AtomicU64,
    sync_auth: Mutex<Option<sync::auth::StoredAuth>>,
    sync_status: Mutex<sync::SyncStatus>,
    sync_lock: Mutex<()>,
    sync_gen: AtomicU64,
}

type CoreState<'a> = State<'a, Arc<Core>>;

impl Core {
    fn store(&self) -> StoreRef<'_> {
        StoreRef(self.store.read())
    }

    pub fn vocab(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut push = |term: String| {
            let trimmed = term.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
                out.push(trimmed.to_string());
            }
        };
        push(self.settings.read().user_name.clone());
        if let Some(s) = self.store.read().as_ref() {
            for t in s.vocab() {
                push(t);
            }
            for t in s.learned_terms(20) {
                push(t);
            }
            for p in s.recent_people(12) {
                push(p);
            }
        }
        out
    }

    fn emit_status(&self) {
        let s = self.status.lock().clone();
        log::log(format!("status {}", serde_json::to_string(&s).unwrap_or_default()));
        let _ = self.app.emit("status", s);
    }

    fn load_asr(self: &Arc<Self>) {
        let epoch = self.asr_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let me = self.clone();
        std::thread::spawn(move || {
            let path = me.settings.read().whisper_model.clone();
            {
                let mut s = me.status.lock();
                if me.asr_gen.load(Ordering::SeqCst) != epoch {
                    return;
                }
                s.asr = "loading".into();
                s.asr_error = None;
            }
            me.emit_status();
            *me.asr.write() = None;
            let result = asr::Asr::load(&path);
            if me.asr_gen.load(Ordering::SeqCst) != epoch {
                return;
            }
            match result {
                Ok(a) => {
                    *me.asr.write() = Some(a);
                    let mut s = me.status.lock();
                    if me.asr_gen.load(Ordering::SeqCst) != epoch {
                        return;
                    }
                    s.asr = "ready".into();
                }
                Err(e) => {
                    let mut s = me.status.lock();
                    if me.asr_gen.load(Ordering::SeqCst) != epoch {
                        return;
                    }
                    s.asr = "error".into();
                    s.asr_error = Some(e.to_string());
                }
            }
            me.emit_status();
        });
    }

    fn llm_configured(&self) -> bool {
        let s = self.settings.read();
        s.cleanup && !s.llm_model.is_empty() && std::path::Path::new(&s.llm_model).exists()
    }

    /// Notes AI runs strictly on demand on Android to save 3-5 GB of RAM while idle or transcribing.
    fn load_llm(self: &Arc<Self>) {
        self.unload_llm();
    }

    fn unload_llm(self: &Arc<Self>) {
        self.llm_idle_gen.fetch_add(1, Ordering::SeqCst);
        let was_running = self.llm.lock().take().is_some();
        if was_running {
            log::log("Notes AI unloaded to free RAM");
        }
        let configured = self.llm_configured();
        let enabled = self.settings.read().cleanup;
        {
            let mut s = self.status.lock();
            s.llm = if !enabled {
                "off".into()
            } else if configured {
                "standby".into()
            } else {
                "error".into()
            };
            s.llm_error = if enabled && !configured {
                Some("Notes AI model isn't downloaded yet — open Setup".into())
            } else {
                None
            };
        }
        self.emit_status();
    }

    pub fn with_llm<T>(self: &Arc<Self>, wait_for_lock: bool, f: impl FnOnce(&mut llm::Llm) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let (enabled, model) = {
            let s = self.settings.read();
            (s.cleanup, s.llm_model.clone())
        };
        if !enabled {
            anyhow::bail!("Notes AI is turned off (transcripts-only mode).");
        }
        if model.is_empty() || !std::path::Path::new(&model).exists() {
            anyhow::bail!("Notes AI model isn't downloaded yet — open Setup.");
        }
        let mut guard = if wait_for_lock {
            self.llm.lock()
        } else {
            self.llm.try_lock_for(Duration::from_secs(2)).ok_or_else(|| anyhow::anyhow!(AI_BUSY))?
        };
        if guard.is_none() {
            {
                let mut s = self.status.lock();
                s.llm = "loading".into();
                s.llm_error = None;
            }
            self.emit_status();
            match llm::Llm::start(&model) {
                Ok(l) => {
                    *guard = Some(l);
                    self.status.lock().llm = "ready".into();
                    self.emit_status();
                }
                Err(e) => {
                    let mut s = self.status.lock();
                    s.llm = "error".into();
                    s.llm_error = Some(e.to_string());
                    drop(s);
                    self.emit_status();
                    return Err(e);
                }
            }
        }
        let result = f(guard.as_mut().expect("llm loaded"));
        drop(guard);
        let epoch = self.llm_idle_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let me = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(120));
            if me.llm_idle_gen.load(Ordering::SeqCst) == epoch {
                if let Some(mut g) = me.llm.try_lock() {
                    if me.llm_idle_gen.load(Ordering::SeqCst) == epoch && g.take().is_some() {
                        log::log("Notes AI idle timeout — unloaded to free RAM");
                        // Update status BEFORE releasing `g` so a waking caller cannot be
                        // clobbered back to "standby" right after starting Notes AI.
                        me.status.lock().llm = if me.llm_configured() { "standby".into() } else { "off".into() };
                        drop(g);
                        me.emit_status();
                    }
                }
            }
        });
        result
    }
}

struct StoreRef<'a>(parking_lot::RwLockReadGuard<'a, Option<Store>>);
impl<'a> StoreRef<'a> {
    fn map<R>(&self, f: impl FnOnce(&Store) -> R) -> Option<R> {
        self.0.as_ref().map(f)
    }
}

fn clean_call_title(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let stem = base.rsplit_once('.').map(|(a, _)| a).unwrap_or(base);
    let cleaned = stem.replace(['_', '-'], " ");
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() { "Phone call".into() } else { collapsed }
}

fn saved_parts(json: &str) -> (Vec<String>, f32) {
    let saved: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let parts: Vec<String> = serde_json::from_value(saved["parts"].clone()).unwrap_or_default();
    let until = if parts.is_empty() { 0.0 } else { saved["until"].as_f64().unwrap_or(0.0) as f32 };
    (parts, until)
}

fn bump_note_gen(core: &Core, id: i64) -> u64 {
    let mut map = core.note_gen.lock();
    let entry = map.entry(id).or_insert(0);
    *entry += 1;
    *entry
}

fn is_current_note_gen(core: &Core, id: i64, epoch: u64) -> bool {
    core.note_gen.lock().get(&id).copied() == Some(epoch)
}

fn write_meeting_notes(core: &Arc<Core>, id: i64, reuse_parts: bool) -> bool {
    let epoch = bump_note_gen(core, id);
    write_meeting_notes_epoch(core, id, reuse_parts, epoch)
}

fn write_meeting_notes_epoch(core: &Arc<Core>, id: i64, reuse_parts: bool, epoch: u64) -> bool {
    let Some(m) = core.store().map(|s| s.meeting(id)).flatten() else { return false };
    let segs: Vec<meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
    if segs.is_empty() && m.my_notes.trim().is_empty() {
        if is_current_note_gen(core, id, epoch) {
            core.store().map(|s| s.set_meeting_notes(id, "Empty call", "Nothing was heard in this recording."));
            let _ = core.app.emit("meetings-changed", ());
        }
        return true;
    }
    let t = Instant::now();
    let others: Vec<String> = m.people.split(" | ").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let template = templates::resolve(&core.settings.read().templates, &m.template);
    let saved = if reuse_parts {
        let (parts, until) = saved_parts(&m.parts);
        if parts.is_empty() { None } else { Some((parts, until)) }
    } else {
        None
    };
    let res = meeting::write_notes(core, &segs, saved, &m.my_notes, &m.cal, &others, &template);
    if !is_current_note_gen(core, id, epoch) {
        log::log(format!("meeting {id}: discarding superseded note generation"));
        return false;
    }
    let written = res.is_ok();
    let (title, notes) = match res {
        Ok((n, parts, until)) => {
            core.store().map(|s| s.set_meeting_parts(id, &serde_json::json!({ "parts": parts, "until": until }).to_string()));
            let first = n.lines().position(|l| !l.trim().is_empty());
            let title = first.and_then(|i| n.lines().nth(i)).and_then(|l| l.strip_prefix("# ")).unwrap_or("Call notes").trim().to_string();
            let body = n
                .lines()
                .enumerate()
                .filter(|(i, l)| !(Some(*i) == first && l.starts_with("# ")))
                .map(|(_, l)| if l.starts_with("# ") { format!("#{l}") } else { l.to_string() })
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string();
            (title, body)
        }
        Err(e) => ("Call notes".to_string(), format!("Couldn't write notes: {e}. The transcript is saved — tap Rewrite.")),
    };
    log::log(format!("meeting {id} notes written in {:.1}s", t.elapsed().as_secs_f32()));
    if is_current_note_gen(core, id, epoch) {
        core.store().map(|s| s.set_meeting_notes(id, &title, &notes));
        let _ = core.app.emit("meetings-changed", ());
        core.schedule_sync();
    }
    written
}

// ---------- commands ----------

#[tauri::command]
fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[tauri::command]
fn init_android(
    core: CoreState,
    data_dir: String,
    native_lib_dir: String,
    ram_gb: f32,
    device: String,
    sync_wrap_key: Option<String>,
) -> Result<Settings, String> {
    let _init_guard = core.init_lock.lock();
    if !core.initialized.load(Ordering::SeqCst) {
        if let Some(ref k) = sync_wrap_key {
            sync::auth::set_device_wrap_key(k);
        }
        let data = if data_dir.trim().is_empty() {
            core.app.path().app_data_dir().unwrap_or_else(|_| std::env::temp_dir().join("seda-android"))
        } else {
            PathBuf::from(data_dir)
        };
        settings::configure_android(data, PathBuf::from(native_lib_dir), ram_gb, device);
        let mut s = Settings::load();
        if !setup::reconcile(&mut s) && s.onboarded {
            s.onboarded = false;
        }
        let _ = s.save();
        let store = Store::open().map_err(|e| e.to_string())?;
        // Any row left marked `live` from a prior crashed session should become visible again.
        for (id, _) in store.live_meetings() {
            store.set_meeting_live(id, false);
        }
        let loaded_auth = sync::auth::load_auth();
        let sync_connected = loaded_auth.is_some();
        let sync_enc = store.kv_get("sync_vault_encrypted").as_deref() == Some("1");
        let sync_unlocked = !sync_enc || loaded_auth.as_ref().is_some_and(|a| a.vault_key().is_some());
        let sync_last = store.kv_get("sync_last_ms").and_then(|v| v.parse().ok()).unwrap_or(0);
        *core.sync_auth.lock() = loaded_auth.clone();
        *core.sync_status.lock() = sync::SyncStatus {
            state: if !sync_connected {
                "disconnected".into()
            } else if sync_enc && !sync_unlocked {
                "needs_passphrase".into()
            } else {
                "idle".into()
            },
            connected: sync_connected,
            enabled: s.sync_enabled,
            encrypted: sync_enc,
            unlocked: sync_unlocked,
            account_name: loaded_auth.as_ref().map(|a| a.account_name.clone()).unwrap_or_default(),
            account_email: loaded_auth.as_ref().map(|a| a.account_email.clone()).unwrap_or_default(),
            last_sync_ms: sync_last,
            error: String::new(),
            has_builtin_client_id: sync::BUILTIN_CLIENT_ID.is_some_and(|v| !v.trim().is_empty()),
            client_id_configured: sync::effective_client_id(&s.sync_client_id).is_some(),
        };
        *core.settings.write() = s.clone();
        *core.store.write() = Some(store);
        core.initialized.store(true, Ordering::SeqCst);
        core.emit_sync_status();
        {
            let c = core.inner().clone();
            std::thread::spawn(move || {
                c.store().map(|st| st.backfill_search());
            });
        }
        if s.sync_enabled && sync_connected {
            let c = core.inner().clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(5));
                let _ = c.run_sync_now(false);
            });
        }
        if s.onboarded {
            core.inner().load_asr();
            core.inner().load_llm();
            // Recover any calls whose note-writing was interrupted by Android background eviction.
            let c = core.inner().clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(3));
                if !c.llm_configured() {
                    return;
                }
                let pending = c.store().map(|st| st.unfinished_meetings()).unwrap_or_default();
                for id in pending {
                    if c.active_imports.lock().contains(&id) {
                        continue;
                    }
                    log::log(format!("recovering interrupted notes for call {id}"));
                    write_meeting_notes(&c, id, false);
                }
            });
        }
        log::log(format!("initialized on {} ({:.1} GB RAM)", settings::device_name(), settings::ram_gb()));
    }
    Ok(core.settings.read().clone())
}

#[tauri::command]
fn get_settings(core: CoreState) -> Settings {
    core.settings.read().clone()
}

#[tauri::command]
fn update_setting(core: CoreState, key: String, value: serde_json::Value) -> Result<Settings, String> {
    const ALLOWED: &[&str] = &[
        "language", "speech_mode", "user_name", "cleanup", "default_template",
        "auto_import_calls", "templates", "sync_enabled", "sync_client_id",
    ];
    if !ALLOWED.contains(&key.as_str()) {
        return Err(format!("setting {key} cannot be modified directly"));
    }
    let _guard = core.settings_lock.lock();
    let mut json = serde_json::to_value(core.settings.read().clone()).map_err(|e| e.to_string())?;
    let obj = json.as_object_mut().ok_or("settings are not an object")?;
    let value = if key == "templates" {
        let list: Vec<templates::Template> = serde_json::from_value(value).map_err(|e| format!("bad value for templates: {e}"))?;
        serde_json::to_value(templates::clean(list)).map_err(|e| e.to_string())?
    } else {
        value
    };
    obj.insert(key, value);
    let mut next: Settings = serde_json::from_value(json).map_err(|e| e.to_string())?;
    let speech_changed = {
        let old = core.settings.read();
        old.language != next.language || old.speech_mode != next.speech_mode
    };
    if speech_changed {
        match setup::speech_model_for(&next.language, &next.speech_mode) {
            Some(p) => next.whisper_model = p,
            None => next.onboarded = false,
        }
    }
    let (reload_asr, reload_llm, old_templates, sync_turned_on, sync_cfg_changed) = {
        let old = core.settings.read();
        (
            old.whisper_model != next.whisper_model,
            old.llm_model != next.llm_model || old.cleanup != next.cleanup,
            if old.templates != next.templates { Some(old.templates.clone()) } else { None },
            !old.sync_enabled && next.sync_enabled,
            old.sync_enabled != next.sync_enabled || old.sync_client_id != next.sync_client_id,
        )
    };
    if let Some(prev_tpls) = old_templates.as_ref() {
        core.store().map(|st| sync::track_template_changes(st, prev_tpls, &next.templates));
    }
    next.save().map_err(|e| e.to_string())?;
    *core.settings.write() = next.clone();
    let _ = core.app.emit("settings-changed", ());
    if sync_cfg_changed {
        core.emit_sync_status();
    }
    if old_templates.is_some() || sync_turned_on {
        core.inner().schedule_sync();
    }
    if reload_asr {
        core.inner().load_asr();
    }
    if reload_llm {
        core.inner().load_llm();
    }
    Ok(next)
}

#[tauri::command]
fn get_status(core: CoreState) -> Status {
    core.status.lock().clone()
}

#[tauri::command]
fn reload_models(core: CoreState) {
    core.inner().load_asr();
    core.inner().load_llm();
}

#[derive(Serialize)]
struct SetupInfo {
    hardware: setup::Hardware,
    packs: BTreeMap<&'static str, Vec<setup::ItemStatus>>,
    models_dir: String,
}

#[tauri::command]
async fn setup_info(language: String, speech_mode: Option<String>) -> Result<SetupInfo, String> {
    let mode = speech_mode.unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || SetupInfo {
        hardware: setup::hardware(),
        packs: ["light", "full", "speech"].into_iter().map(|p| (p, setup::status(p, &language, &mode))).collect(),
        models_dir: setup::models_dir().to_string_lossy().into_owned(),
    })
    .await
    .map_err(|e| format!("Could not inspect device hardware: {e}"))
}

#[tauri::command]
fn setup_download(core: CoreState, pack: String) {
    if core.downloading_setup.swap(true, Ordering::SeqCst) {
        return;
    }
    let core = core.inner().clone();
    std::thread::spawn(move || {
        struct Reset(Arc<Core>);
        impl Drop for Reset {
            fn drop(&mut self) {
                self.0.downloading_setup.store(false, Ordering::SeqCst);
            }
        }
        let _reset = Reset(core.clone());
        let app = core.app.clone();
        let (language, speech_mode) = {
            let s = core.settings.read();
            (s.language.clone(), s.speech_mode.clone())
        };
        let result = setup::download_missing(&pack, &language, &speech_mode, &|id, done, total| {
            let _ = app.emit("setup-progress", serde_json::json!({ "id": id, "done": done, "total": total }));
        });
        if let Err(e) = result {
            log::log(format!("setup failed: {e:#}"));
            let _ = app.emit("setup-done", serde_json::json!({ "ok": false, "error": format!("{e:#}") }));
            return;
        }
        let (speech, llm) = setup::resolved_paths(&pack, &language, &speech_mode);
        let cleanup_on = pack != "speech";
        // Unload active engines before removing replaced model files so file handles/RAM release cleanly.
        *core.asr.write() = None;
        core.unload_llm();
        {
            let _guard = core.settings_lock.lock();
            let mut s = core.settings.write();
            s.whisper_model = speech.clone();
            s.cleanup = cleanup_on;
            if cleanup_on {
                s.llm_model = llm.clone();
            } else {
                s.llm_model.clear();
            }
            s.onboarded = true;
            let _ = s.save();
        }
        setup::cleanup_unused_models(&speech, &llm, cleanup_on);
        let _ = app.emit("settings-changed", ());
        core.load_asr();
        core.load_llm();
        let _ = app.emit("setup-done", serde_json::json!({ "ok": true }));
    });
}

#[tauri::command]
fn setup_cancel() {
    setup::CANCEL.store(true, Ordering::SeqCst);
}

/// Check whether a call recording key has already been imported into Seda.
#[tauri::command]
fn imported_sources(core: CoreState) -> Vec<String> {
    core.store()
        .map(|s| s.kv_get("imported_sources").and_then(|j| serde_json::from_str::<Vec<String>>(&j).ok()).unwrap_or_default())
        .unwrap_or_default()
}

fn mark_source_imported(core: &Core, key: &str) {
    core.store().map(|s| s.mark_source_imported_atomic(key));
}

fn delete_cache_wav(wav_path: &str) {
    // Only allow deleting temporary WAVs strictly inside the app's cache directory.
    if let Some(cache_root) = settings::data_dir().parent().map(|p| p.join("cache")) {
        if let (Ok(canon_cache), Ok(canon_wav)) = (std::fs::canonicalize(&cache_root), std::fs::canonicalize(wav_path)) {
            if canon_wav.starts_with(&canon_cache) {
                let _ = std::fs::remove_file(&canon_wav);
            }
        }
    }
}

/// Import a decoded 16 kHz mono WAV (from Android call recording, Share Sheet, or live mic
/// recording), transcribe it locally with Whisper, and generate structured notes.
#[tauri::command]
async fn import_audio_wav(
    core: State<'_, Arc<Core>>,
    wav_path: String,
    title: String,
    my_notes: String,
    template: String,
    source_key: String,
    delete_wav: bool,
) -> Result<i64, String> {
    let core = core.inner().clone();
    if core.asr.read().is_none() {
        return Err("Speech model is still loading — wait a few seconds and try again.".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        // Validate WAV header and duration cheaply (~0 RAM) before spawning; full PCM loading
        // happens inside `transcribe_lock` so queued calls never stack 200+ MB buffers in RAM.
        let secs = {
            let reader = hound::WavReader::open(&wav_path).map_err(|e| format!("Couldn't read audio: {e}"))?;
            let spec = reader.spec();
            let ch = spec.channels.max(1) as f64;
            let rate = spec.sample_rate.max(1) as f64;
            (reader.len() as f64 / ch) / rate
        };
        if secs < 0.5 {
            if delete_wav {
                delete_cache_wav(&wav_path);
            }
            return Err("Recording is too short (under 1 second).".into());
        }
        if !secs.is_finite() || secs > audio::MAX_WAV_SECS {
            if delete_wav {
                delete_cache_wav(&wav_path);
            }
            return Err("Recording exceeds maximum supported length (3 hours).".into());
        }

        let stamp = chrono::Local::now().to_rfc3339();
        let id = core
            .store()
            .map(|s| s.try_begin_meeting(&stamp))
            .ok_or("Database not ready")?
            .map_err(|e| format!("Couldn't save call: {e}"))?;
        let cal_title = clean_call_title(&title);
        let tpl = if template.is_empty() { core.settings.read().default_template.clone() } else { template };
        core.active_imports.lock().insert(id);
        core.store().map(|s| {
            s.set_meeting_meta(id, "", &cal_title);
            if !tpl.is_empty() {
                s.set_meeting_template(id, &tpl);
            }
            s.update_meeting_recording(id, secs, "[]", &my_notes);
            s.set_meeting_live(id, false);
        });
        mark_source_imported(&core, &source_key);
        let _ = core.app.emit("meetings-changed", ());

        let c = core.clone();
        std::thread::spawn(move || {
            struct ImportCleanup {
                core: Arc<Core>,
                id: i64,
                wav_path: String,
                delete_wav: bool,
            }
            impl Drop for ImportCleanup {
                fn drop(&mut self) {
                    self.core.active_imports.lock().remove(&self.id);
                    if self.delete_wav {
                        delete_cache_wav(&self.wav_path);
                    }
                }
            }
            let _cleanup = ImportCleanup { core: c.clone(), id, wav_path: wav_path.clone(), delete_wav };
            // Strictly serialize transcription jobs and free Notes AI RAM first so Android stays
            // smooth and never enters a low-memory swap storm.
            let _job = c.transcribe_lock.lock();
            c.unload_llm();

            let mut samples = match audio::load_wav(&wav_path) {
                Ok(s) => s,
                Err(e) => {
                    c.store().map(|s| s.set_meeting_notes(id, &cal_title, &format!("Couldn't read audio: {e}")));
                    let _ = c.app.emit("meetings-changed", ());
                    let _ = c.app.emit("import-progress", serde_json::json!({ "id": id, "stage": "done", "pct": 100 }));
                    return;
                }
            };
            let actual_secs = (samples.len() as f64 / audio::RATE as f64).max(secs);
            let raw_peak = audio::peak(&samples);
            let raw_rms = audio::rms(&samples);
            let gain = audio::condition_speech(&mut samples);
            log::log(format!(
                "import wav: {:.1}s ({} samples), peak={:.4}, rms={:.4}, peak_gain={:.1}x",
                actual_secs, samples.len(), raw_peak, raw_rms, gain
            ));

            if raw_peak < 0.0002 {
                c.store().map(|s| {
                    s.set_meeting_notes(
                        id,
                        &cal_title,
                        "## Recording was completely silent (0% audio)\n- Android 15 mutes standard microphone recording during active cellular calls unless Seda's Call Recording Helper is enabled.\n- To fix this permanently (one-time 2-step setup):\n  - Open Seda **Settings → Call Recording Helper → 1. Allow restricted settings** (tap ⋮ in the top-right corner of App Info → *Allow restricted settings*).\n  - Tap **2. Enable in Accessibility** and turn ON **Seda Call Recorder**.\n  - Turn ON **Auto-record phone calls** and grant the Phone & Microphone permissions.",
                    )
                });
                let _ = c.app.emit("meetings-changed", ());
                let _ = c.app.emit("import-progress", serde_json::json!({ "id": id, "stage": "done", "pct": 100 }));
                return;
            }

            let lang = c.settings.read().language.clone();
            let vocab = c.vocab();
            let _ = c.app.emit("import-progress", serde_json::json!({ "id": id, "stage": "transcribing", "pct": 0, "segs": 0 }));
            let mut live_segs: Vec<meeting::Segment> = Vec::new();
            let segs = {
                let guard = c.asr.read();
                match guard.as_ref() {
                    Some(asr) => asr.transcribe_recording(
                        &samples,
                        &lang,
                        &vocab,
                        "Call",
                        |text| c.store().map(|s| s.apply_fixes(text)).unwrap_or_else(|| text.to_string()),
                        |frac, maybe_seg| {
                            if let Some(seg) = maybe_seg {
                                live_segs.push(seg.clone());
                                if let Ok(transcript) = serde_json::to_string(&live_segs) {
                                    // Never overwrite `my_notes` during live chunk updates and avoid O(N^2) FTS5 reindexing.
                                    c.store().map(|s| s.update_meeting_transcript_no_index(id, actual_secs, &transcript));
                                    let _ = c.app.emit("meetings-changed", ());
                                }
                            }
                            let _ = c.app.emit(
                                "import-progress",
                                serde_json::json!({ "id": id, "stage": "transcribing", "pct": (frac * 100.0).round() as u32, "segs": live_segs.len() }),
                            );
                        },
                    ),
                    None => Err(anyhow::anyhow!("Speech model not loaded")),
                }
            };
            // Free the raw PCM buffer (up to ~230 MB for a 1-hour call) BEFORE Notes AI (Gemma) loads.
            drop(samples);
            match segs {
                Ok(segs) => {
                    log::log(format!("meeting {id}: transcribed {} segments from {:.1}s audio", segs.len(), actual_secs));
                    let transcript = serde_json::to_string(&segs).unwrap_or_else(|_| "[]".into());
                    c.store().map(|s| s.update_meeting_transcript(id, actual_secs, &transcript));
                    let _ = c.app.emit("meetings-changed", ());
                    if !c.settings.read().cleanup {
                        let summary = if segs.is_empty() {
                            "Nothing was heard in this recording."
                        } else {
                            "Notes AI is turned off (transcripts-only mode). Open the **Transcript** tab to read or copy the full call."
                        };
                        c.store().map(|s| s.set_meeting_notes(id, &cal_title, summary));
                        let _ = c.app.emit("meetings-changed", ());
                    } else {
                        let _ = c.app.emit("import-progress", serde_json::json!({ "id": id, "stage": "notes", "pct": 100 }));
                        write_meeting_notes(&c, id, false);
                    }
                }
                Err(e) => {
                    c.store().map(|s| s.set_meeting_notes(id, &cal_title, &format!("Transcription failed: {e}")));
                    let _ = c.app.emit("meetings-changed", ());
                }
            }
            let _ = c.app.emit("import-progress", serde_json::json!({ "id": id, "stage": "done", "pct": 100 }));
        });
        Ok(id)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn meetings_list(core: CoreState) -> Vec<store::Meeting> {
    core.store().map(|s| s.meetings()).unwrap_or_default()
}

#[tauri::command]
fn meeting_get(core: CoreState, id: i64) -> Option<store::Meeting> {
    core.store().map(|s| s.meeting(id)).flatten()
}

#[tauri::command]
fn meeting_delete(core: CoreState, id: i64) {
    core.store().map(|s| s.delete_meeting(id));
    let _ = core.app.emit("meetings-changed", ());
    core.inner().schedule_sync();
    let n = core.compact_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let c = core.inner().clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        if c.compact_gen.load(Ordering::SeqCst) == n {
            c.store().map(|s| s.compact_search());
        }
    });
}

#[tauri::command]
fn meeting_save_notes(core: CoreState, id: i64, title: String, notes: String) {
    bump_note_gen(&core, id);
    let prev = core.store().map(|s| s.meeting(id)).flatten().map(|m| m.notes).unwrap_or_default();
    let trimmed = notes.trim();
    core.store().map(|s| {
        s.set_meeting_notes(id, title.trim(), trimmed);
        let learned = s.learn_from_meeting_edit(&prev, trimmed);
        if !learned.is_empty() {
            log::log(format!("learned {} spelling fix(es) from meeting notes edit", learned.len()));
        }
    });
    let _ = core.app.emit("meetings-changed", ());
    core.inner().schedule_sync();
}

#[tauri::command]
fn meeting_update_my_notes(core: CoreState, id: i64, text: String) {
    core.store().map(|s| s.update_my_notes(id, &text));
    let _ = core.app.emit("meetings-changed", ());
    core.inner().schedule_sync();
}

#[tauri::command]
fn meeting_renotes(core: CoreState, id: i64) {
    let epoch = bump_note_gen(&core, id);
    core.store().map(|s| s.set_meeting_notes(id, "", ""));
    let _ = core.app.emit("meetings-changed", ());
    let c = core.inner().clone();
    std::thread::spawn(move || {
        write_meeting_notes_epoch(&c, id, false, epoch);
    });
}

fn seg_duration(segs: &[meeting::Segment]) -> f64 {
    let total: f32 = segs.iter().map(|s| (s.end - s.start).max(1.0)).sum();
    let span = segs
        .first()
        .zip(segs.last())
        .map(|(a, b)| (b.end.max(b.start) - a.start).max(1.0))
        .unwrap_or(0.0);
    total.min(span).max(1.0) as f64
}

#[tauri::command]
async fn meeting_split(core: State<'_, Arc<Core>>, id: i64) -> Result<Vec<i64>, String> {
    if !core.llm_configured() {
        return Err("Notes AI isn't installed yet.".into());
    }
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let m = core.store().map(|s| s.meeting(id)).flatten().ok_or("Call not found")?;
        let segs: Vec<meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
        if segs.len() < 4 {
            return Err("This call is too short to split into separate conversations.".into());
        }
        let groups = core
            .with_llm(false, |llm| llm.split_conversations(&segs))
            .map_err(|e| e.to_string())?;
        if groups.len() < 2 {
            return Err("Seda only found one conversation in this recording.".into());
        }
        let prepared: Vec<(String, f64, String)> = groups
            .into_iter()
            .map(|(hint_title, gsegs)| {
                let secs = seg_duration(&gsegs);
                let transcript = serde_json::to_string(&gsegs).unwrap_or_else(|_| "[]".into());
                (hint_title, secs, transcript)
            })
            .collect();
        let ids = core
            .store()
            .map(|s| s.split_meeting_atomic(id, &m.ts, &m.my_notes, &m.template, &prepared))
            .ok_or("Database unavailable")?
            .map_err(|e| e.to_string())?;
        log::log(format!("meeting {id}: split into {} conversations ({:?})", ids.len(), ids));
        let _ = core.app.emit("meetings-changed", ());
        let c = core.clone();
        let write_ids = ids.clone();
        std::thread::spawn(move || {
            for mid in write_ids {
                write_meeting_notes(&c, mid, false);
            }
        });
        Ok(ids)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn meeting_rebuild(core: CoreState, id: i64) -> Result<(), String> {
    if !core.llm_configured() {
        return Err("Notes AI isn't installed yet.".into());
    }
    rebuild_notes(core.inner(), id);
    Ok(())
}

fn rebuild_notes(core: &Arc<Core>, id: i64) {
    let Some(m) = core.store().map(|s| s.meeting(id)).flatten() else { return };
    if m.title.trim().is_empty() && m.notes.trim().is_empty() {
        return;
    }
    let epoch = bump_note_gen(core, id);
    core.store().map(|s| s.set_meeting_notes(id, "", ""));
    let _ = core.app.emit("meetings-changed", ());
    let c = core.clone();
    std::thread::spawn(move || {
        if !write_meeting_notes_epoch(&c, id, true, epoch) && is_current_note_gen(&c, id, epoch) {
            c.store().map(|s| s.set_meeting_notes(id, &m.title, &m.notes));
            let _ = c.app.emit("meetings-changed", ());
        }
    });
}

#[tauri::command]
fn meeting_templates(core: CoreState) -> Vec<templates::TemplateInfo> {
    templates::all(&core.settings.read().templates)
}

#[tauri::command]
fn meeting_set_template(core: CoreState, id: i64, template: String) -> Result<(), String> {
    let known = template.is_empty() || templates::all(&core.settings.read().templates).iter().any(|t| t.t.id == template);
    if !known {
        return Err("That template doesn't exist any more.".into());
    }
    let m = core.store().map(|s| s.meeting(id)).flatten().ok_or("Call not found")?;
    if m.template == template {
        return Ok(());
    }
    core.store().map(|s| s.set_meeting_template(id, &template));
    let said = !(m.transcript.trim().is_empty() || m.transcript.trim() == "[]");
    if !said && m.my_notes.trim().is_empty() {
        return Ok(());
    }
    if !core.llm_configured() {
        return Err("Notes AI isn't installed yet. The template is saved for next time.".into());
    }
    rebuild_notes(core.inner(), id);
    Ok(())
}

#[tauri::command]
fn meeting_export_text(core: CoreState, id: i64, what: String) -> Result<String, String> {
    let m = core.store().map(|s| s.meeting(id)).flatten().ok_or("Call not found")?;
    if what == "mine" {
        return Ok(m.my_notes.trim().to_string());
    }
    let parts = match what.as_str() {
        "notes" => export::What { notes: true, mine: false, transcript: false },
        "transcript" => export::What { notes: false, mine: false, transcript: true },
        "all" => export::What::ALL,
        _ => return Err(format!("Unknown export: {what}")),
    };
    let me = core.settings.read().user_name.clone();
    Ok(export::markdown(&m, &me, &parts))
}

#[derive(Serialize, Deserialize, Clone)]
struct ChatTurn {
    role: String,
    text: String,
    #[serde(default)]
    edited: bool,
    #[serde(default)]
    sources: Vec<Source>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Source {
    n: u32,
    id: i64,
    title: String,
    ts: String,
    cited: bool,
}

fn split_notes_reply(reply: &str, nonce: &str) -> (String, Option<String>) {
    let open = format!("<notes_{nonce}>");
    let close = format!("</notes_{nonce}>");
    if let (Some(a), Some(b)) = (reply.find(&open), reply.rfind(&close)) {
        if b > a + open.len() {
            let said = format!("{}{}", &reply[..a], &reply[b + close.len()..]);
            return (said.trim().to_string(), Some(reply[a + open.len()..b].trim().to_string()));
        }
    }
    (reply.trim().to_string(), None)
}

/// Only grant `meeting_ask` the `<notes_{nonce}>` edit-capability token when the user's own
/// question explicitly asks to modify the saved notes (never on read-only Q&A, so indirect
/// prompt injection inside call transcripts cannot overwrite saved notes).
fn question_requests_note_edit(question: &str) -> bool {
    let q = question.trim().to_lowercase();
    if q.is_empty() {
        return false;
    }
    if q.contains("ticket update")
        || q.contains("work log")
        || q.contains("follow-up email")
        || q.contains("draft an email")
        || q.contains("write an email")
    {
        return false;
    }
    let has_verb = [
        "edit", "update", "rewrite", "shorten", "shorter", "longer", "expand", "change", "fix",
        "rename", "reorganize", "reorganise", "clean up", "translate", "add ", "remove ", "delete ",
        "replace ", "make notes", "make the notes", "make it shorter", "condense",
    ]
    .iter()
    .any(|v| q.contains(v));
    let has_target = [
        "notes", "note", "title", "heading", "section", "bullet", "action item", "next step",
        "decision", "summary", "it shorter", "them shorter", "to english", "to persian", "to farsi",
        "to spanish", "to french", "to german", "to greek", "to chinese", "to arabic",
    ]
    .iter()
    .any(|t| q.contains(t));
    has_verb && has_target
}

#[tauri::command]
async fn meeting_ask(core: State<'_, Arc<Core>>, id: i64, question: String) -> Result<Vec<ChatTurn>, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let m = core.store().map(|s| s.meeting(id)).flatten().ok_or("Call not found")?;
        let segs: Vec<meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
        let mut chat: Vec<ChatTurn> = serde_json::from_str(&m.chat).unwrap_or_default();
        let history: Vec<(String, String)> = chat.iter().map(|t| (t.role.clone(), t.text.clone())).collect();
        let context = meeting::ask_context(&m.title, &m.notes, &segs, &question);
        let allow_edit = question_requests_note_edit(&question);
        let nonce = allow_edit.then(llm::random_nonce);
        let reply = {
            let user = core.settings.read().user_name.clone();
            core.with_llm(false, |llm| llm.ask_meeting(&context, &history, &question, &user, nonce.as_deref()))
                .map_err(|e| e.to_string())?
        };
        let (answer, new_notes) = match nonce.as_deref() {
            Some(n) => split_notes_reply(&reply, n),
            None => (reply.trim().to_string(), None),
        };
        let edited = new_notes.is_some();
        if let Some(new) = new_notes {
            bump_note_gen(&core, id);
            let cleaned = llm::clean_notes_markdown(&new);
            let title = cleaned.lines().find_map(|l| l.strip_prefix("# ")).unwrap_or(&m.title).trim();
            let title = title.strip_prefix("Meeting notes:").unwrap_or(title).trim();
            let body = cleaned.lines().filter(|l| !l.starts_with("# ")).collect::<Vec<_>>().join("\n");
            core.store().map(|s| s.set_meeting_notes(id, title, llm::drop_empty_sections(body.trim()).trim()));
        }
        let answer = if answer.is_empty() && edited { "Updated the notes.".to_string() } else { answer };
        chat.push(ChatTurn { role: "you".into(), text: question, edited: false, sources: Vec::new() });
        chat.push(ChatTurn { role: "ai".into(), text: answer, edited, sources: Vec::new() });
        core.store().map(|s| s.set_meeting_chat(id, &serde_json::to_string(&chat).unwrap_or_default()));
        let _ = core.app.emit("meetings-changed", ());
        core.schedule_sync();
        Ok(chat)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn meeting_clear_chat(core: CoreState, id: i64) {
    core.store().map(|s| s.set_meeting_chat(id, "[]"));
    core.inner().schedule_sync();
}

#[derive(Serialize)]
struct SearchHit {
    id: i64,
    field: &'static str,
    snippet: [String; 3],
}

#[tauri::command]
async fn meetings_search(core: State<'_, Arc<Core>>, query: String) -> Result<Vec<SearchHit>, String> {
    let core = core.inner().clone();
    Ok(tauri::async_runtime::spawn_blocking(move || {
        let Some(expr) = search::match_expr(&query, search::Mode::All) else { return Vec::new() };
        let terms = search::terms(&query);
        let hits = core.store().map(|s| s.search_meetings(&expr, 100)).unwrap_or_default();
        hits.into_iter()
            .enumerate()
            .map(|(i, (id, _))| {
                let (field, snippet) = match (i < 30).then(|| core.store().map(|s| s.meeting(id)).flatten()).flatten() {
                    Some(m) => hit_snippet(&m, &terms),
                    None => ("title", Default::default()),
                };
                SearchHit { id, field, snippet }
            })
            .collect()
    })
    .await
    .unwrap_or_default())
}

fn hit_snippet(m: &store::Meeting, terms: &[String]) -> (&'static str, [String; 3]) {
    for line in [m.title.as_str(), m.cal.as_str()] {
        if let Some(s) = search::snippet(line, terms) {
            return ("title", s);
        }
    }
    for line in m.notes.lines().chain(m.my_notes.lines()) {
        let plain = line.trim().trim_start_matches(['#', '-', '*', ' ']).replace("**", "");
        if let Some(s) = search::snippet(&plain, terms) {
            return ("notes", s);
        }
    }
    let segs: Vec<meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
    for seg in &segs {
        if let Some(s) = search::snippet(&seg.text, terms) {
            return ("said", s);
        }
    }
    ("title", Default::default())
}

fn ask_thread(core: &Core) -> Vec<ChatTurn> {
    core.store()
        .map(|s| s.kv_get("ask_all").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default())
        .unwrap_or_default()
}

#[tauri::command]
fn meetings_ask_log(core: CoreState) -> Vec<ChatTurn> {
    ask_thread(&core)
}

#[tauri::command]
fn meetings_ask_clear(core: CoreState) {
    core.store().map(|s| s.kv_set("ask_all", "[]"));
}

#[tauri::command]
async fn meetings_ask(core: State<'_, Arc<Core>>, question: String, ids: Option<Vec<i64>>) -> Result<Vec<ChatTurn>, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let question = question.trim().to_string();
        if question.is_empty() {
            return Err("Type a question first.".into());
        }
        let mut thread = ask_thread(&core);
        let all = core.store().map(|s| s.meetings()).unwrap_or_default();
        let base_scope: Vec<store::Meeting> = match &ids {
            Some(ids) => all.into_iter().filter(|m| ids.contains(&m.id)).collect(),
            None => all,
        };
        if base_scope.is_empty() {
            return Err("No calls to ask about yet.".into());
        }
        // Apply date cue filtering ("yesterday", "this week", "last week") when matching calls exist.
        let now = chrono::Local::now();
        let scope: Vec<store::Meeting> = if let Some((from, to)) = search::date_cue(&question, now) {
            let in_range: Vec<store::Meeting> = base_scope
                .iter()
                .filter(|m| {
                    chrono::DateTime::parse_from_rfc3339(&m.ts)
                        .map(|t| {
                            let loc = t.with_timezone(&chrono::Local);
                            loc >= from && loc <= to
                        })
                        .unwrap_or(false)
                })
                .map(|m| store::Meeting {
                    id: m.id, ts: m.ts.clone(), secs: m.secs, title: m.title.clone(), transcript: String::new(),
                    notes: String::new(), my_notes: String::new(), chat: String::new(), people: m.people.clone(),
                    cal: m.cal.clone(), template: m.template.clone(), parts: String::new(),
                })
                .collect();
            if in_range.is_empty() { base_scope } else { in_range }
        } else {
            base_scope
        };
        let titles = scope.iter().map(|m| m.title.as_str()).collect::<Vec<_>>().join(" ");
        let (ctx, k) = if search::mostly_persian(&format!("{question} {titles}")) { (4_500usize, 4usize) } else { (6_500, 6) };
        let mut chosen: Vec<i64> = search::match_expr(&question, search::Mode::Any)
            .and_then(|e| core.store().map(|s| s.search_meetings(&e, 40)))
            .unwrap_or_default()
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| scope.iter().any(|m| m.id == *id))
            .take(k)
            .collect();
        let (user, user_lang) = {
            let s = core.settings.read();
            (s.user_name.clone(), s.language.clone())
        };
        let today = now.format("%A, %-d %B %Y").to_string();
        let history: Vec<(String, String)> = thread
            .iter()
            .map(|t| (t.role.clone(), if t.role == "ai" { search::citations(&t.text, 0).0 } else { t.text.clone() }))
            .collect();
        let (reply, mut sources) = core
            .with_llm(false, |llm| {
                if chosen.len() < 3 {
                    if let Ok(kw) = llm.search_keywords(&question, &user_lang) {
                        let extra: Vec<String> = kw.split([',', '،', '\n']).filter_map(|w| search::match_expr(w, search::Mode::Any)).map(|e| format!("({e})")).collect();
                        if !extra.is_empty() {
                            let again: Vec<i64> = core
                                .store()
                                .map(|s| s.search_meetings(&extra.join(" OR "), 40))
                                .unwrap_or_default()
                                .into_iter()
                                .map(|(id, _)| id)
                                .filter(|id| scope.iter().any(|m| m.id == *id))
                                .take(k)
                                .collect();
                            if again.len() > chosen.len() {
                                chosen = again;
                            }
                        }
                    }
                }
                if chosen.is_empty() {
                    chosen = scope.iter().take(4).map(|m| m.id).collect();
                }
                chosen.sort();
                let share = ctx / chosen.len().max(1);
                let words: HashSet<String> = search::content_words(&question).into_iter().collect();
                let notes_only = words.is_empty();
                let intent = search::intent(&question);
                let mut blocks = Vec::new();
                let mut sources = Vec::new();
                for id in &chosen {
                    let Some(m) = core.store().map(|s| s.meeting(*id)).flatten() else { continue };
                    let n = blocks.len() + 1;
                    let segs: Vec<meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
                    blocks.push(meeting::digest(n, &m, &segs, &words, intent, share, notes_only));
                    let title = [m.title.trim(), m.cal.trim()].into_iter().find(|t| !t.is_empty()).unwrap_or("Call").to_string();
                    sources.push(Source { n: n as u32, id: m.id, title, ts: m.ts.clone(), cited: false });
                }
                let reply = llm.ask_meetings(&blocks.join("\n\n"), &history, &question, &user, &today)?;
                Ok((reply, sources))
            })
            .map_err(|e| e.to_string())?;
        let (answer, cited) = search::citations(&reply, sources.len());
        for s in &mut sources {
            s.cited = cited.contains(&(s.n as usize));
        }
        thread.push(ChatTurn { role: "you".into(), text: question, edited: false, sources: Vec::new() });
        thread.push(ChatTurn { role: "ai".into(), text: answer, edited: false, sources });
        let extra = thread.len().saturating_sub(20);
        thread.drain(..extra);
        core.store().map(|s| s.kv_set("ask_all", &serde_json::to_string(&thread).unwrap_or_else(|_| "[]".into())));
        Ok(thread)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn vocab_list(core: CoreState) -> Vec<String> {
    core.store().map(|s| s.vocab()).unwrap_or_default()
}
#[tauri::command]
fn vocab_add(core: CoreState, term: String) {
    if !term.trim().is_empty() {
        core.store().map(|s| s.add_vocab(&term));
        core.inner().schedule_sync();
    }
}
#[tauri::command]
fn vocab_remove(core: CoreState, term: String) {
    core.store().map(|s| s.remove_vocab(&term));
    core.inner().schedule_sync();
}

// ---------- cross-device OneDrive sync ----------

impl Core {
    fn sync_status_snapshot(&self) -> sync::SyncStatus {
        let s = self.settings.read();
        let mut st = self.sync_status.lock().clone();
        st.enabled = s.sync_enabled;
        st.has_builtin_client_id = sync::BUILTIN_CLIENT_ID.is_some_and(|v| !v.trim().is_empty());
        st.client_id_configured = sync::effective_client_id(&s.sync_client_id).is_some();
        st
    }

    fn emit_sync_status(&self) {
        let st = self.sync_status_snapshot();
        let _ = self.app.emit("sync-status", st);
    }

    fn build_onedrive_transport(self: &Arc<Self>) -> Result<sync::transport::OneDriveTransport, String> {
        let core = self.clone();
        let provider: sync::transport::TokenProvider = Arc::new(move |force_refresh| {
            let mut auth = core
                .sync_auth
                .lock()
                .clone()
                .ok_or(sync::transport::TransportError::Unauthorized)?;
            let now = store::now_utc_ms();
            if !force_refresh && !auth.access_token.is_empty() && now + 120_000 < auth.expires_at_ms {
                return Ok(auth.access_token.clone());
            }
            if auth.refresh_token.is_empty() {
                return Err(sync::transport::TransportError::Unauthorized);
            }
            let cid = sync::effective_client_id(&core.settings.read().sync_client_id)
                .unwrap_or_else(|| auth.client_id.clone());
            let tok = sync::transport::refresh_access_token(&cid, &auth.refresh_token)?;
            auth.access_token = tok.access_token.clone();
            if let Some(rt) = tok.refresh_token.filter(|s| !s.is_empty()) {
                auth.refresh_token = rt;
            }
            auth.expires_at_ms = store::now_utc_ms() + tok.expires_in.max(60) * 1000;
            let _ = sync::auth::save_auth(&auth);
            *core.sync_auth.lock() = Some(auth);
            Ok(tok.access_token)
        });
        sync::transport::OneDriveTransport::new(provider).map_err(|e| e.to_string())
    }

    fn schedule_sync(self: &Arc<Self>) {
        if !self.settings.read().sync_enabled || self.sync_auth.lock().is_none() {
            return;
        }
        let state = self.sync_status.lock().state.clone();
        if state == "needs_passphrase" || state == "auth_expired" || state == "connecting" {
            return;
        }
        let epoch = self.sync_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let c = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(8));
            if c.sync_gen.load(Ordering::SeqCst) != epoch {
                return;
            }
            if !c.active_imports.lock().is_empty() {
                return;
            }
            let _ = c.run_sync_now(false);
        });
    }

    fn run_sync_now(self: &Arc<Self>, manual: bool) -> Result<sync::SyncStatus, String> {
        let Some(_guard) = self.sync_lock.try_lock() else {
            if manual {
                return Err("Sync is already running.".into());
            }
            return Ok(self.sync_status_snapshot());
        };
        let auth = match self.sync_auth.lock().clone() {
            Some(a) => a,
            None => return Err("Connect OneDrive first.".into()),
        };
        if !manual && !self.settings.read().sync_enabled {
            return Ok(self.sync_status_snapshot());
        }
        {
            let mut st = self.sync_status.lock();
            st.state = "syncing".into();
            st.error.clear();
        }
        self.emit_sync_status();

        let transport = match self.build_onedrive_transport() {
            Ok(t) => t,
            Err(e) => {
                let mut st = self.sync_status.lock();
                st.state = "error".into();
                st.error = e.clone();
                drop(st);
                self.emit_sync_status();
                return Err(e);
            }
        };
        let local_templates = self.settings.read().templates.clone();
        let vault_key = auth.vault_key();
        let store_guard = self.store.read();
        let Some(store) = store_guard.as_ref() else {
            let mut st = self.sync_status.lock();
            st.state = "idle".into();
            drop(st);
            self.emit_sync_status();
            return Err("Database not initialized yet.".into());
        };

        let result = sync::run_sync_with_transport(store, &local_templates, &transport, vault_key.as_deref());
        match result {
            Ok(report) => {
                let now = store::now_utc_ms();
                store.kv_set("sync_last_ms", &now.to_string());
                store.kv_set("sync_vault_encrypted", if report.vault_encrypted { "1" } else { "0" });
                let acct = auth.account_email.trim().to_ascii_lowercase();
                if !acct.is_empty() {
                    store.kv_set("sync_last_account", &acct);
                }
                if report.deleted > 0 {
                    store.compact_search();
                }
                drop(store_guard);
                if report.vault_key_retired {
                    let mut updated_auth = auth.clone();
                    updated_auth.set_vault_key(None, None);
                    let _ = sync::auth::save_auth(&updated_auth);
                    *self.sync_auth.lock() = Some(updated_auth);
                }
                if let Some(merged_tpls) = report.merged_templates {
                    let _g = self.settings_lock.lock();
                    let mut s = self.settings.write();
                    s.templates = merged_tpls;
                    let _ = s.save();
                    drop(s);
                    let _ = self.app.emit("settings-changed", ());
                }
                if report.changed_meetings {
                    let _ = self.app.emit("meetings-changed", ());
                }
                if report.changed_vocab || report.changed_fixes {
                    let _ = self.app.emit("vocab-changed", ());
                }
                {
                    let mut st = self.sync_status.lock();
                    st.state = "idle".into();
                    st.connected = true;
                    st.encrypted = report.vault_encrypted;
                    st.unlocked = !report.vault_encrypted || (vault_key.is_some() && !report.vault_key_retired);
                    st.last_sync_ms = now;
                    st.error.clear();
                }
                if report.pulled > 0 || report.pushed > 0 || report.deleted > 0 || report.conflicts > 0 {
                    log::log(format!(
                        "onedrive sync: pulled {}, pushed {}, deleted {}, conflicts {}",
                        report.pulled, report.pushed, report.deleted, report.conflicts
                    ));
                }
                self.emit_sync_status();
                Ok(self.sync_status_snapshot())
            }
            Err(sync::SyncError::NeedsPassphrase) => {
                store.kv_set("sync_vault_encrypted", "1");
                drop(store_guard);
                {
                    let mut st = self.sync_status.lock();
                    st.state = "needs_passphrase".into();
                    st.encrypted = true;
                    st.unlocked = false;
                    st.error = "This OneDrive vault is end-to-end encrypted. Enter your passphrase to unlock it.".into();
                }
                self.emit_sync_status();
                Err("Passphrase required to unlock synced notes.".into())
            }
            Err(sync::SyncError::VaultDowngraded) => {
                store.kv_set("sync_vault_encrypted", "1");
                drop(store_guard);
                let msg = "Sync paused: your OneDrive vault unexpectedly stopped reporting encryption. Re-enable encryption or explicitly turn it off before syncing.".to_string();
                log::log(format!("onedrive sync halted: {msg}"));
                {
                    let mut st = self.sync_status.lock();
                    st.state = "error".into();
                    st.encrypted = true;
                    st.unlocked = false;
                    st.error = msg.clone();
                }
                self.emit_sync_status();
                Err(msg)
            }
            Err(sync::SyncError::AuthExpired) => {
                drop(store_guard);
                {
                    let mut st = self.sync_status.lock();
                    st.state = "auth_expired".into();
                    st.error = "OneDrive sign-in expired — please sign in again.".into();
                }
                self.emit_sync_status();
                Err("OneDrive sign-in expired — please sign in again.".into())
            }
            Err(sync::SyncError::Failed(msg)) => {
                drop(store_guard);
                log::log(format!("onedrive sync error: {msg}"));
                {
                    let mut st = self.sync_status.lock();
                    st.state = "error".into();
                    st.error = msg.clone();
                }
                self.emit_sync_status();
                Err(msg)
            }
        }
    }
}

#[tauri::command]
fn sync_status(core: CoreState) -> sync::SyncStatus {
    core.sync_status_snapshot()
}

#[tauri::command]
fn sync_start_auth(core: CoreState) -> Result<String, String> {
    let client_id = sync::effective_client_id(&core.settings.read().sync_client_id).ok_or_else(|| {
        "Add your Microsoft Entra ID Application (Client) ID in OneDrive Sync setup first.".to_string()
    })?;
    let store_guard = core.store.read();
    let store = store_guard.as_ref().ok_or("Database not initialized yet.")?;
    let url = sync::auth::start_android_oauth(store, &client_id).map_err(|e| e.to_string())?;
    drop(store_guard);
    {
        let mut st = core.sync_status.lock();
        st.state = "connecting".into();
        st.error.clear();
    }
    core.emit_sync_status();
    Ok(url)
}

#[tauri::command]
async fn sync_complete_auth(core: State<'_, Arc<Core>>, code: String, state: String) -> Result<sync::SyncStatus, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let auth = {
            let store_guard = core.store.read();
            let store = store_guard.as_ref().ok_or("Database not initialized yet.")?;
            sync::auth::complete_android_oauth(store, &code, &state).map_err(|e| e.to_string())
        };
        match auth {
            Ok(a) => {
                let name = a.account_name.clone();
                let email = a.account_email.clone();
                let norm_email = email.trim().to_ascii_lowercase();
                let switched_with_local_data = {
                    let store_guard = core.store.read();
                    store_guard.as_ref().is_some_and(|s| {
                        let prev = s
                            .kv_get("sync_last_account")
                            .map(|v| v.trim().to_ascii_lowercase())
                            .unwrap_or_default();
                        let diff_acct = !prev.is_empty() && !norm_email.is_empty() && prev != norm_email;
                        let has_local = !s.sync_finished_meetings().is_empty()
                            || !s.vocab().is_empty()
                            || !s.fixes().is_empty();
                        diff_acct && has_local
                    })
                };
                *core.sync_auth.lock() = Some(a);
                {
                    let _g = core.settings_lock.lock();
                    let mut s = core.settings.write();
                    s.sync_enabled = !switched_with_local_data;
                    let _ = s.save();
                }
                let _ = core.app.emit("settings-changed", ());
                {
                    let mut st = core.sync_status.lock();
                    st.connected = true;
                    st.enabled = !switched_with_local_data;
                    st.account_name = name;
                    st.account_email = email;
                    st.state = "idle".into();
                    st.error = if switched_with_local_data {
                        "Signed in as a different Microsoft account — tap Sync now to merge local notes into this account, or Disconnect.".into()
                    } else {
                        String::new()
                    };
                }
                core.emit_sync_status();
                log::log("onedrive sync connected");
                if !switched_with_local_data {
                    if !norm_email.is_empty() {
                        core.store().map(|s| s.kv_set("sync_last_account", &norm_email));
                    }
                    let _ = core.run_sync_now(true);
                }
                Ok(core.sync_status_snapshot())
            }
            Err(msg) => {
                let mut st = core.sync_status.lock();
                st.state = if st.connected { "idle".into() } else { "disconnected".into() };
                st.error = msg.clone();
                drop(st);
                core.emit_sync_status();
                Err(msg)
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn sync_disconnect(core: CoreState) -> sync::SyncStatus {
    let _guard = core.sync_lock.lock();
    sync::auth::clear_auth();
    *core.sync_auth.lock() = None;
    core.store().map(|s| {
        s.sync_state_clear_all();
        s.sync_tombstones_clear_all();
        s.kv_delete("sync_last_ms");
        s.kv_delete("sync_vault_encrypted");
        s.kv_delete("sync_pending_vault");
        s.kv_delete("sync_pkce_pending");
    });
    {
        let _g = core.settings_lock.lock();
        let mut s = core.settings.write();
        s.sync_enabled = false;
        let _ = s.save();
    }
    let _ = core.app.emit("settings-changed", ());
    *core.sync_status.lock() = sync::SyncStatus { state: "disconnected".into(), ..Default::default() };
    core.emit_sync_status();
    log::log("onedrive sync disconnected");
    core.sync_status_snapshot()
}

#[tauri::command]
async fn sync_now(core: State<'_, Arc<Core>>) -> Result<sync::SyncStatus, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.run_sync_now(true))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn sync_set_passphrase(core: State<'_, Arc<Core>>, passphrase: String) -> Result<sync::SyncStatus, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = core.sync_lock.try_lock().ok_or("Sync is already running.")?;
        let mut auth = core.sync_auth.lock().clone().ok_or("Connect OneDrive first.")?;
        let current_key = auth.vault_key();
        let locally_encrypted = core.store().map(|s| s.kv_get("sync_vault_encrypted")).flatten().as_deref() == Some("1");
        if core.sync_status.lock().state == "needs_passphrase" || (locally_encrypted && current_key.is_none()) {
            return Err("Unlock the encrypted vault with your current passphrase before changing it.".into());
        }
        {
            let mut st = core.sync_status.lock();
            st.state = "syncing".into();
            st.error.clear();
        }
        core.emit_sync_status();
        let transport = core.build_onedrive_transport()?;
        let local_templates = core.settings.read().templates.clone();
        let store_guard = core.store.read();
        let store = store_guard.as_ref().ok_or("Database not initialized yet.")?;
        match sync::enable_vault_encryption(store, &local_templates, &transport, current_key.as_deref(), &passphrase) {
            Ok((manifest, key)) => {
                let now = store::now_utc_ms();
                store.kv_set("sync_last_ms", &now.to_string());
                store.kv_set("sync_vault_encrypted", "1");
                drop(store_guard);
                auth.set_vault_key(Some(&key), manifest.salt.as_deref());
                sync::auth::save_auth(&auth).map_err(|e| e.to_string())?;
                *core.sync_auth.lock() = Some(auth);
                {
                    let mut st = core.sync_status.lock();
                    st.state = "idle".into();
                    st.encrypted = true;
                    st.unlocked = true;
                    st.last_sync_ms = now;
                    st.error.clear();
                }
                core.emit_sync_status();
                Ok(core.sync_status_snapshot())
            }
            Err(e) => {
                drop(store_guard);
                let msg = e.to_string();
                let mut st = core.sync_status.lock();
                st.state = "error".into();
                st.error = msg.clone();
                drop(st);
                core.emit_sync_status();
                Err(msg)
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn sync_unlock(core: State<'_, Arc<Core>>, passphrase: String) -> Result<sync::SyncStatus, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        {
            let _guard = core.sync_lock.try_lock().ok_or("Sync is already running.")?;
            let mut auth = core.sync_auth.lock().clone().ok_or("Connect OneDrive first.")?;
            let transport = core.build_onedrive_transport()?;
            let (manifest, key) = sync::unlock_remote_vault(&transport, &passphrase).map_err(|e| e.to_string())?;
            auth.set_vault_key(Some(&key), manifest.salt.as_deref());
            sync::auth::save_auth(&auth).map_err(|e| e.to_string())?;
            *core.sync_auth.lock() = Some(auth);
            {
                let mut st = core.sync_status.lock();
                st.encrypted = true;
                st.unlocked = true;
                st.error.clear();
            }
        }
        core.run_sync_now(true)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn sync_disable_encryption(core: State<'_, Arc<Core>>) -> Result<sync::SyncStatus, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = core.sync_lock.try_lock().ok_or("Sync is already running.")?;
        let mut auth = core.sync_auth.lock().clone().ok_or("Connect OneDrive first.")?;
        let current_key = auth.vault_key();
        let locally_encrypted = core.store().map(|s| s.kv_get("sync_vault_encrypted")).flatten().as_deref() == Some("1");
        if core.sync_status.lock().state == "needs_passphrase" || (locally_encrypted && current_key.is_none()) {
            return Err("Unlock the vault with your passphrase before turning off encryption.".into());
        }
        {
            let mut st = core.sync_status.lock();
            st.state = "syncing".into();
            st.error.clear();
        }
        core.emit_sync_status();
        let transport = core.build_onedrive_transport()?;
        let local_templates = core.settings.read().templates.clone();
        let store_guard = core.store.read();
        let store = store_guard.as_ref().ok_or("Database not initialized yet.")?;
        match sync::disable_vault_encryption(store, &local_templates, &transport, current_key.as_deref()) {
            Ok(()) => {
                let now = store::now_utc_ms();
                store.kv_set("sync_last_ms", &now.to_string());
                store.kv_set("sync_vault_encrypted", "0");
                drop(store_guard);
                auth.set_vault_key(None, None);
                sync::auth::save_auth(&auth).map_err(|e| e.to_string())?;
                *core.sync_auth.lock() = Some(auth);
                {
                    let mut st = core.sync_status.lock();
                    st.state = "idle".into();
                    st.encrypted = false;
                    st.unlocked = true;
                    st.last_sync_ms = now;
                    st.error.clear();
                }
                core.emit_sync_status();
                Ok(core.sync_status_snapshot())
            }
            Err(e) => {
                drop(store_guard);
                let msg = e.to_string();
                let mut st = core.sync_status.lock();
                st.state = "error".into();
                st.error = msg.clone();
                drop(st);
                core.emit_sync_status();
                Err(msg)
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn check_update() -> Result<update::UpdateInfo, String> {
    tauri::async_runtime::spawn_blocking(update::check)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn download_update(core: State<'_, Arc<Core>>, apk_url: String) -> Result<String, String> {
    if core
        .downloading_update
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("An update download is already in progress.".into());
    }
    let core_ref = core.inner().clone();
    let app = core.app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        struct Reset(Arc<Core>);
        impl Drop for Reset {
            fn drop(&mut self) {
                self.0.downloading_update.store(false, Ordering::SeqCst);
            }
        }
        let _reset = Reset(core_ref);
        update::download_apk(&apk_url, &|done, total| {
            let _ = app.emit("update-progress", serde_json::json!({ "done": done, "total": total }));
        })
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"));
    res
}

fn redact_url_tokens(report: &str) -> String {
    let mut out = String::with_capacity(report.len());
    let mut rest = report;
    const PARAMS: &[&str] = &["tempauth=", "sig=", "access_token=", "refresh_token=", "code=", "client_secret="];
    while !rest.is_empty() {
        let lower = rest.to_ascii_lowercase();
        let next_hit = PARAMS
            .iter()
            .filter_map(|p| lower.find(p).map(|idx| (idx, p.len())))
            .min_by_key(|(idx, _)| *idx);
        let Some((idx, plen)) = next_hit else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..idx + plen]);
        out.push_str("<redacted>");
        let after = &rest[idx + plen..];
        let val_end = after
            .find(|c: char| matches!(c, '&' | ' ' | '\t' | '\r' | '\n' | '"' | '\'' | ')' | ']'))
            .unwrap_or(after.len());
        rest = &after[val_end..];
    }
    out
}

#[tauri::command]
fn diagnostics(core: CoreState) -> String {
    let status = core.status.lock().clone();
    let s = core.settings.read().clone();
    let model_name = std::path::Path::new(&s.whisper_model)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("none");
    let llm_name = std::path::Path::new(&s.llm_model)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("none");
    let data_dir = settings::data_dir();
    let log = std::fs::read_to_string(data_dir.join("seda.log")).unwrap_or_default();
    let tail: Vec<&str> = log.lines().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect();
    let llama_log = std::fs::read_to_string(data_dir.join("llama.log")).unwrap_or_default();
    let llama_tail: Vec<&str> = llama_log.lines().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect();
    let raw = format!(
        "Seda Android {}\ndevice: {} ({:.1} GB RAM)\nspeech: {} (ARM64 CPU · {} · {}) {}\nnotes AI: {} ({}) {}\nlanguage: {} · template: {}\n--- log ---\n{}\n--- notes AI log ---\n{}",
        env!("CARGO_PKG_VERSION"),
        settings::device_name(),
        settings::ram_gb(),
        status.asr,
        if s.speech_mode.is_empty() { "fast" } else { &s.speech_mode },
        model_name,
        status.asr_error.unwrap_or_default(),
        status.llm,
        llm_name,
        status.llm_error.unwrap_or_default(),
        s.language,
        s.default_template,
        tail.join("\n"),
        llama_tail.join("\n")
    );
    let data_prefix = data_dir.to_string_lossy();
    let scrubbed = if data_prefix.is_empty() { raw } else { raw.replace(data_prefix.as_ref(), "<app_data>") };
    redact_url_tokens(&scrubbed)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            app_version, init_android, get_settings, update_setting, get_status, reload_models,
            setup_info, setup_download, setup_cancel,
            imported_sources, import_audio_wav,
            meetings_list, meeting_get, meeting_delete, meeting_save_notes,
            meeting_update_my_notes, meeting_renotes, meeting_split, meeting_rebuild,
            meeting_templates, meeting_set_template, meeting_export_text,
            meeting_ask, meeting_clear_chat,
            meetings_search, meetings_ask, meetings_ask_log, meetings_ask_clear,
            vocab_list, vocab_add, vocab_remove,
            sync_status, sync_start_auth, sync_complete_auth, sync_disconnect, sync_now,
            sync_set_passphrase, sync_unlock, sync_disable_encryption,
            check_update, download_update, diagnostics
        ])
        .setup(|app| {
            let core = Arc::new(Core {
                app: app.handle().clone(),
                settings: RwLock::new(Settings::default()),
                settings_lock: Mutex::new(()),
                store: RwLock::new(None),
                asr: RwLock::new(None),
                asr_gen: AtomicU64::new(0),
                transcribe_lock: Mutex::new(()),
                active_imports: Mutex::new(HashSet::new()),
                note_gen: Mutex::new(HashMap::new()),
                llm: Mutex::new(None),
                llm_idle_gen: AtomicU64::new(0),
                status: Mutex::new(Status { asr: "off".into(), llm: "off".into(), ..Default::default() }),
                init_lock: Mutex::new(()),
                initialized: AtomicBool::new(false),
                downloading_setup: AtomicBool::new(false),
                downloading_update: AtomicBool::new(false),
                compact_gen: AtomicU64::new(0),
                sync_auth: Mutex::new(None),
                sync_status: Mutex::new(sync::SyncStatus { state: "disconnected".into(), ..Default::default() }),
                sync_lock: Mutex::new(()),
                sync_gen: AtomicU64::new(0),
            });
            app.manage(core);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Seda");
}
