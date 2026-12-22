mod asr;
mod audio;
mod detect;
mod export;
mod hotkey;
mod llm;
mod meeting;
mod outlook;
mod search;
mod settings;
mod smart;
mod store;
mod sync;
mod templates;
mod log;
mod setup;
mod update;
mod win;

use hotkey::HotkeyEvent;
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use settings::{Binding, Settings};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use store::Store;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};

#[derive(Serialize, Clone, Default)]
pub struct Status {
    asr: String, // "loading" | "ready" | "error" | "off"
    asr_error: Option<String>,
    asr_model: String,
    asr_gpu: Option<bool>,
    llm: String,
    llm_error: Option<String>,
    llm_model: String,
}

fn friendly_model_name(path: &str) -> String {
    let file = std::path::Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or("");
    match file {
        "ggml-fa-turbo-q5_0.bin" => "Whisper Turbo — Persian + English".into(),
        "ggml-large-v3-turbo-q5_0.bin" => "Whisper Large v3 Turbo (multilingual)".into(),
        "gemma-4-E4B-it-Q4_K_M.gguf" => "Gemma 4 E4B (local)".into(),
        "gemma-4-E2B-it-Q4_K_M.gguf" => "Gemma 4 E2B (lightweight local)".into(),
        "" => String::new(),
        other => other.to_string(),
    }
}

#[derive(Serialize, Clone)]
struct PillState {
    state: &'static str, // listening | transcribing | polishing | done | empty | error | cancelled | idle | hidden
    app: String,
    message: String,
    /// "dot" = the round button (click to dictate, drag to move). "pill" = the status capsule.
    shape: &'static str,
    /// Clicking this capsule stops the recording and pastes it. Used when the desktop icon started it.
    click_stop: bool,
}

struct ActiveRec {
    rec: audio::Recording,
    started: Instant,
    exe: String,
    title: String,
    /// The window in front when recording started (where the text will be pasted).
    target: isize,
    live: Arc<Mutex<LiveText>>,
    /// Per-session stop flag so a sleeping live-transcriber/meter thread from a finished dictation
    /// can never steal audio from a new dictation started within 500 ms.
    stop: Arc<AtomicBool>,
    /// Text already in that window, read when recording started.
    context: Arc<Mutex<String>>,
}

/// Text transcribed while you were still talking: everything up to sample `done` (16 kHz).
struct LiveText {
    done: usize,
    /// Samples already transcribed and drained from `audio` when `save_audio` is off.
    dropped_samples: usize,
    parts: Vec<String>,
    /// Lowest Whisper token confidence across live chunks (used to auto-trigger smart polish on accents).
    min_conf: f32,
    /// The audio taken from the recorder so far (16 kHz). The recorder keeps only what came after.
    audio: Vec<f32>,
}

impl Default for LiveText {
    fn default() -> Self {
        Self { done: 0, dropped_samples: 0, parts: Vec::new(), min_conf: 1.0, audio: Vec::new() }
    }
}

struct FixSession {
    hwnd: isize,
    title: String,
    original: String,
    req: u64,
}

/// Call detection (see detect.rs and watch_calls).
#[derive(Default)]
struct CallState {
    /// The call app the pop-up is asking about.
    asking: Option<&'static str>,
    /// Calls the user said "Not now" to, or stopped recording by hand: not offered again until they end.
    dismissed: Vec<&'static str>,
    /// The meeting was started for this call, so it stops by itself when the call ends.
    linked: Option<&'static str>,
    gone_since: Option<Instant>,
    /// The mic and speakers are still opening. The card already says notes are starting,
    /// and this poll must not hide it or ask again until that open finishes.
    starting: bool,
    /// Last state emitted to the `call` card window so a late-mounting WebView always syncs cleanly.
    card_state: String,
    card_app: String,
    /// Suppresses starting new call detection briefly after Seda itself finishes dictating or testing
    /// the mic (prevents Bluetooth HFP audio profile switches from falsely triggering a call).
    self_mic_until: Option<Instant>,
}

/// Pop-up sizes (logical px): listening/transcribing capsule, capsule with words, idle circle.
const PILL: (f64, f64) = (184.0, 36.0);
const PILL_TEXT: (f64, f64) = (430.0, 36.0);
const PILL_IDLE: (f64, f64) = (50.0, 50.0);

/// The idle circle is a small square. The status capsule is a wide short bar, so a late clip
/// can tell them apart and will not turn the capsule into a disc.
fn small_square(width: i32, height: i32) -> bool {
    width >= 8 && height >= 8 && width < 220 && (width - height).abs() <= 4
}

pub struct Core {
    app: AppHandle,
    settings: RwLock<Settings>,
    /// Serialises read-modify-write updates in `update_setting` so back-to-back UI toggles never clobber each other.
    settings_lock: Mutex<()>,
    store: Store,
    asr: RwLock<Option<asr::Asr>>,
    asr_gen: AtomicU64,
    llm: Mutex<Option<llm::Llm>>,
    llm_gen: AtomicU64,
    /// Serialises `Llm::start` so rapid reloads/toggles never spawn competing 5.5 GB processes.
    llm_load_lock: Mutex<()>,
    status: Mutex<Status>,
    rec: Mutex<Option<ActiveRec>>,
    recording: Arc<AtomicBool>,
    pill_gen: AtomicU64,
    /// Latest pill state so the pill WebView can sync immediately on cold boot or reload.
    pill_state: Mutex<PillState>,
    /// This dictation was started from the on-screen circle, so the circle stays put and a second click stops it.
    from_dot: AtomicBool,
    fix: Mutex<Option<FixSession>>,
    fix_gen: AtomicU64,
    mic_test: Mutex<Option<audio::Recording>>,
    mic_test_gen: AtomicU64,
    meeting: Mutex<Option<meeting::Meeting>>,
    /// Monotonic generation per meeting ID so overlapping note writes/rebuilds never clobber a newer write.
    note_gen: Mutex<std::collections::HashMap<i64, u64>>,
    call: Mutex<CallState>,
    downloading_setup: AtomicBool,
    sync_auth: Mutex<Option<sync::auth::StoredAuth>>,
    sync_status: Mutex<sync::SyncStatus>,
    sync_lock: Mutex<()>,
    sync_gen: AtomicU64,
    sync_cancel: Arc<AtomicBool>,
    sync_connecting: AtomicBool,
    sync_connect_gen: AtomicU64,
    sync_auth_gen: AtomicU64,
}

type CoreState<'a> = State<'a, Arc<Core>>;

impl Core {
    /// Personal words to spell right: the user's own name first (so it is never truncated),
    /// then personal vocabulary, then top self-learned corrections, then recent meeting attendees.
    fn vocab(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut push = |term: String| {
            let trimmed = term.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
                out.push(trimmed.to_string());
            }
        };
        let user_name = self.settings.read().user_name.clone();
        let first_name = smart::display_name(&user_name);
        push(first_name);
        push(user_name);
        for t in self.store.vocab() {
            push(t);
        }
        for t in self.store.learned_terms(20) {
            push(t);
        }
        for p in self.store.recent_people(12) {
            push(p);
        }
        out
    }

    fn emit_status(&self) {
        let s = self.status.lock().clone();
        log::log(format!("status {}", serde_json::to_string(&s).unwrap_or_default()));
        let _ = self.app.emit("status", s);
        self.tray_idle();
    }

    /// Tray icon = status light: grey starting, green ready, red recording, amber working.
    fn set_tray(&self, kind: &str) {
        use std::sync::OnceLock;
        static LAST_KIND: Mutex<&'static str> = Mutex::new("");
        static ICONS: OnceLock<[Option<tauri::image::Image<'static>>; 4]> = OnceLock::new();
        let (idx, static_kind, tip) = match kind {
            "rec" => (0, "rec", "Seda — listening"),
            "busy" => (1, "busy", "Seda — writing…"),
            "ready" => (2, "ready", "Seda — ready"),
            _ => (3, "off", "Seda — starting up"),
        };
        {
            let mut last = LAST_KIND.lock();
            if *last == static_kind {
                return;
            }
            *last = static_kind;
        }
        let icons = ICONS.get_or_init(|| {
            const REC: &[u8] = include_bytes!("../icons/tray/tray-rec-32.png");
            const BUSY: &[u8] = include_bytes!("../icons/tray/tray-busy-32.png");
            const READY: &[u8] = include_bytes!("../icons/tray/tray-ready-32.png");
            const OFF: &[u8] = include_bytes!("../icons/tray/tray-off-32.png");
            [
                tauri::image::Image::from_bytes(REC).ok().map(tauri::image::Image::to_owned),
                tauri::image::Image::from_bytes(BUSY).ok().map(tauri::image::Image::to_owned),
                tauri::image::Image::from_bytes(READY).ok().map(tauri::image::Image::to_owned),
                tauri::image::Image::from_bytes(OFF).ok().map(tauri::image::Image::to_owned),
            ]
        });
        if let (Some(tray), Some(img)) = (self.app.tray_by_id("main"), icons[idx].as_ref()) {
            let _ = tray.set_icon(Some(img.clone()));
            let _ = tray.set_tooltip(Some(tip));
        }
    }

    fn tray_idle(&self) {
        if self.rec.lock().is_some() {
            return;
        }
        let ready = self.status.lock().asr == "ready";
        self.set_tray(if ready { "ready" } else { "off" });
    }

    fn load_asr(self: &Arc<Self>) {
        let epoch = self.asr_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let me = self.clone();
        std::thread::spawn(move || {
            let (path, lang) = {
                let s = me.settings.read();
                (s.whisper_model.clone(), s.language.clone())
            };
            {
                let mut s = me.status.lock();
                if me.asr_gen.load(Ordering::SeqCst) != epoch {
                    return;
                }
                s.asr = "loading".into();
                s.asr_error = None;
                s.asr_model = friendly_model_name(&path);
                s.asr_gpu = None;
            }
            me.emit_status();
            *me.asr.write() = None;
            // Real GPU warm-up (bypasses VAD so Vulkan compiles shaders now instead of on first speech).
            let warm = |a: asr::Asr| a.warmup(&lang).map(|()| a);
            let result = asr::Asr::load(&path, true).and_then(&warm).or_else(|e| {
                // Some graphics drivers lack what the GPU path needs: fall back to the CPU (slower, but works).
                log::log(format!("speech model on GPU failed ({e:#}); trying CPU"));
                asr::Asr::load(&path, false).and_then(&warm)
            });
            if me.asr_gen.load(Ordering::SeqCst) != epoch {
                // Superseded by a newer load while loading: drop this stale model cleanly.
                return;
            }
            match result {
                Ok(a) => {
                    let gpu = a.gpu;
                    *me.asr.write() = Some(a);
                    let mut s = me.status.lock();
                    if me.asr_gen.load(Ordering::SeqCst) != epoch {
                        return;
                    }
                    s.asr = "ready".into();
                    s.asr_gpu = Some(gpu);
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

    fn load_llm(self: &Arc<Self>) {
        let epoch = self.llm_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let me = self.clone();
        std::thread::spawn(move || {
            let _load_guard = me.llm_load_lock.lock();
            if me.llm_gen.load(Ordering::SeqCst) != epoch {
                return;
            }
            *me.llm.lock() = None;
            let (enabled, server, model) = {
                let s = me.settings.read();
                (s.cleanup, s.llm_server.clone(), s.llm_model.clone())
            };
            {
                let mut s = me.status.lock();
                if me.llm_gen.load(Ordering::SeqCst) != epoch {
                    return;
                }
                s.llm = if enabled { "loading".into() } else { "off".into() };
                s.llm_error = None;
                s.llm_model = if enabled { friendly_model_name(&model) } else { String::new() };
            }
            me.emit_status();
            if !enabled {
                return;
            }
            match llm::Llm::start(&server, &model) {
                Ok(l) => {
                    if me.llm_gen.load(Ordering::SeqCst) != epoch {
                        drop(l);
                        return;
                    }
                    *me.llm.lock() = Some(l);
                    me.status.lock().llm = "ready".into();
                }
                Err(e) => {
                    if me.llm_gen.load(Ordering::SeqCst) != epoch {
                        return;
                    }
                    let mut s = me.status.lock();
                    s.llm = "error".into();
                    s.llm_error = Some(e.to_string());
                }
            }
            me.emit_status();
        });
    }

    // ---------- pill ----------

    /// Look up the DPI scale factor for a Win32 monitor rectangle from Tauri's monitor list.
    fn scale_for_bounds(&self, b: win::MonitorBounds, fallback_win: &tauri::WebviewWindow) -> f64 {
        if let Ok(monitors) = self.app.available_monitors() {
            for m in monitors {
                let p = m.position();
                let s = m.size();
                if p.x == b.monitor_left
                    && p.y == b.monitor_top
                    && s.width as i32 == b.monitor_width()
                    && s.height as i32 == b.monitor_height()
                {
                    return m.scale_factor();
                }
            }
        }
        fallback_win.scale_factor().unwrap_or(1.0)
    }

    fn pill(&self, state: &'static str, app: &str, message: impl Into<String>) {
        let message = message.into();
        // Never log what was said (the log ends up in "Copy diagnostics"): Seda's own error and
        // status messages are fine, dictated text is logged as a length only.
        let note = if matches!(state, "error" | "empty" | "cancelled") { message.clone() } else { format!("{} chars", message.chars().count()) };
        log::log(format!("pill {state} {note}"));
        match state {
            "listening" => self.set_tray("rec"),
            "transcribing" | "polishing" => self.set_tray("busy"),
            _ => self.tray_idle(),
        }
        // A click on the desktop icon starts the same capsule the shortcut uses.
        // That capsule accepts one more click to stop and paste, because there is no key to release.
        let click_stop = state == "listening" && self.from_dot.load(Ordering::SeqCst);
        let payload = PillState { state, app: app.to_string(), message, shape: "pill", click_stop };
        let generation = {
            let mut ps = self.pill_state.lock();
            let g = self.pill_gen.fetch_add(1, Ordering::SeqCst) + 1;
            *ps = payload.clone();
            g
        };
        let _ = self.app.emit_to("pill", "pill", payload);
        self.present_pill_on_main(state, false, generation);
        let linger = match state {
            "done" => Some(1800),
            "empty" | "cancelled" => Some(1500),
            "error" => Some(3800),
            _ => None,
        };
        if let Some(ms) = linger {
            let app = self.app.clone();
            let core = app.state::<Arc<Core>>().inner().clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(ms));
                if core.pill_gen.load(Ordering::SeqCst) == generation {
                    core.rest_pill(generation);
                }
            });
        }
    }

    /// Back to idle: either the circle (if the user wants one) or nothing at all.
    /// `generation` is the pill update this rest belongs to. A newer update (a click that
    /// already started dictation) wins, so a late rest cannot cover the listening capsule.
    fn rest_pill(&self, generation: u64) {
        let dot = self.settings.read().idle_dot;
        let state = if dot { "idle" } else { "hidden" };
        let payload = PillState { state, app: String::new(), message: String::new(), shape: "dot", click_stop: false };
        {
            let mut ps = self.pill_state.lock();
            if self.pill_gen.load(Ordering::SeqCst) != generation {
                return;
            }
            *ps = payload.clone();
        }
        let _ = self.app.emit_to("pill", "pill", payload);
        if dot {
            self.present_pill_on_main("idle", true, generation);
            return;
        }
        std::thread::sleep(Duration::from_millis(220)); // let the exit animation play
        let app = self.app.clone();
        let _ = self.app.run_on_main_thread(move || {
            let core = app.state::<Arc<Core>>().inner().clone();
            // Checked ON the main thread right next to win::hide so a concurrent `pill("listening")`
            // dispatched to the main thread can never be hidden by a stale rest.
            if core.pill_gen.load(Ordering::SeqCst) == generation {
                if let Some(w) = app.get_webview_window("pill") {
                    if let Ok(h) = w.hwnd() {
                        win::hide(h.0 as isize);
                    }
                }
            }
        });
    }

    /// Run pill styling, placement, and `HWND_TOPMOST` presentation strictly on the UI thread,
    /// guarded by `generation` so rapid state changes never race or hide each other.
    fn present_pill_on_main(&self, state: &'static str, dot: bool, generation: u64) {
        let app = self.app.clone();
        let _ = self.app.run_on_main_thread(move || {
            let core = app.state::<Arc<Core>>().inner().clone();
            if core.pill_gen.load(Ordering::SeqCst) != generation {
                return;
            }
            if let Some(w) = app.get_webview_window("pill") {
                core.present_pill(&w, state, dot, generation);
            }
        });
    }

    /// Show the pill window as either the round button (`dot`) or the status capsule.
    /// Must run on the main UI thread.
    fn present_pill(&self, w: &tauri::WebviewWindow, state: &str, dot: bool, generation: u64) {
        let wide = matches!(state, "error" | "empty" | "done" | "polishing");
        let size = if dot { PILL_IDLE } else if wide { PILL_TEXT } else { PILL };
        self.style_pill(w, dot);
        if dot {
            self.place_idle_dot(w);
        } else {
            self.place_pill(w, size);
        }
        if let Ok(h) = w.hwnd() {
            let hwnd = h.0 as isize;
            // The idle icon takes clicks. So does a capsule that the icon started, so a second
            // click can stop and paste. A shortcut capsule stays click-through.
            let click_stop = !dot && state == "listening" && self.from_dot.load(Ordering::SeqCst);
            win::make_overlay(hwnd, !dot && !click_stop);
            win::clip_icon(hwnd, false, 0, 0);
            win::show_no_activate(hwnd);
        }
        if dot {
            // A resize can clear DWM attributes and leave a light square frame. Re-apply once the
            // new size lands, skipping if a newer update already showed the capsule.
            let app = self.app.clone();
            std::thread::spawn(move || {
                for delay in [50u64, 150] {
                    std::thread::sleep(Duration::from_millis(delay));
                    let app_inner = app.clone();
                    let _ = app.run_on_main_thread(move || {
                        let core = app_inner.state::<Arc<Core>>().inner().clone();
                        if core.pill_gen.load(Ordering::SeqCst) != generation {
                            return;
                        }
                        let Some(win) = app_inner.get_webview_window("pill") else { return };
                        let Ok(outer) = win.outer_size() else { return };
                        if !small_square(outer.width as i32, outer.height as i32) {
                            return;
                        }
                        let Ok(h) = win.hwnd() else { return };
                        let hwnd = h.0 as isize;
                        win::round_corners(hwnd, false);
                        win::clear_dark_corners(hwnd);
                        win::clip_icon(hwnd, false, 0, 0);
                        win::raise_topmost(hwnd);
                    });
                }
            });
        }
    }

    /// The circle's saved spot (clamped onto a live monitor), or the bottom centre the first time.
    fn place_idle_dot(&self, w: &tauri::WebviewWindow) {
        let (x, y) = {
            let s = self.settings.read();
            (s.dot_x, s.dot_y)
        };
        if let (Some(x), Some(y)) = (x, y) {
            if let Some((cx, cy, scale)) = self.clamp_dot_to_monitor(x, y) {
                let px = (PILL_IDLE.0 * scale).round() as i32;
                let py = (PILL_IDLE.1 * scale).round() as i32;
                if let Ok(h) = w.hwnd() {
                    win::place_topmost_overlay(h.0 as isize, cx, cy, px, py);
                    return;
                }
            }
        }
        self.place_pill(w, PILL_IDLE);
    }

    /// Find the monitor containing `(x, y)` and clamp the idle circle fully inside it so a
    /// disconnected or rearranged screen never leaves the circle off-screen.
    fn clamp_dot_to_monitor(&self, x: i32, y: i32) -> Option<(i32, i32, f64)> {
        let monitors = self.app.available_monitors().ok()?;
        for m in monitors {
            let p = m.position();
            let s = m.size();
            let left = p.x;
            let top = p.y;
            let right = p.x + s.width as i32;
            let bottom = p.y + s.height as i32;
            if x >= left - 40 && y >= top - 40 && x <= right + 40 && y <= bottom + 40 {
                let scale = m.scale_factor();
                let pw = (PILL_IDLE.0 * scale).round() as i32;
                let ph = (PILL_IDLE.1 * scale).round() as i32;
                let (cx, cy) = win::clamp_to_rect(x, y, pw, ph, left, top, right, bottom);
                return Some((cx, cy, scale));
            }
        }
        None
    }

    /// Configure the pill window's background alpha and Windows 11 corner rounding.
    fn style_pill(&self, w: &tauri::WebviewWindow, dot: bool) {
        // Alpha 0 lets the desktop show through the icon's corners. The capsule stays solid.
        let _ = w.set_background_color(Some(tauri::window::Color(
            if dot { 0 } else { 0x14 },
            if dot { 0 } else { 0x12 },
            if dot { 0 } else { 0x10 },
            if dot { 0 } else { 255 },
        )));
        if let Ok(h) = w.hwnd() {
            let hwnd = h.0 as isize;
            win::round_corners(hwnd, !dot);
            if dot {
                win::clear_dark_corners(hwnd);
            }
        }
    }

    /// Bottom (or top) centre of the active screen: determined directly via Win32 `MonitorFromWindow`
    /// with cursor/primary fallback, sized for that monitor's DPI, clamped strictly inside `rcWork`,
    /// and placed atomically as `HWND_TOPMOST` so mixed-DPI multi-monitor setups never lose it.
    fn place_pill(&self, w: &tauri::WebviewWindow, (lw, lh): (f64, f64)) {
        let Ok(h) = w.hwnd() else { return };
        let hwnd = h.0 as isize;
        let Some(bounds) = win::target_monitor_bounds(hwnd) else { return };
        let scale = self.scale_for_bounds(bounds, w);
        let pw = ((lw * scale).round() as i32).min(bounds.work_width().saturating_sub(16)).max(32);
        let ph = ((lh * scale).round() as i32).min(bounds.work_height().saturating_sub(16)).max(24);
        let margin = (24.0 * scale).round() as i32;
        let at_top = self.settings.read().pill_position == "top";
        let raw_x = bounds.work_left + (bounds.work_width() - pw) / 2;
        let raw_y = if at_top {
            bounds.work_top + margin
        } else {
            bounds.work_bottom - ph - margin
        };
        let (x, y) = win::clamp_to_rect(raw_x, raw_y, pw, ph, bounds.work_left, bounds.work_top, bounds.work_right, bounds.work_bottom);
        win::place_topmost_overlay(hwnd, x, y, pw, ph);
    }

    // ---------- dictation ----------

    /// Modes: "hold" (talk while held), "toggle" (press to start, press to stop),
    /// "both" (a quick tap starts hands-free recording; holding works like push-to-talk).
    fn on_hotkey(self: &Arc<Self>, ev: HotkeyEvent) {
        let mode = self.settings.read().dictate_mode.clone();
        if !matches!(ev, HotkeyEvent::Seen(_)) {
            log::log(format!("hotkey {ev:?} (mode {mode})"));
        }
        match ev {
            HotkeyEvent::DictateDown => {
                if self.rec.lock().is_some() {
                    // Hold mode ignores a second press. A circle-started session is click-to-toggle,
                    // so the shortcut stops it too.
                    if mode != "hold" || self.from_dot.load(Ordering::SeqCst) {
                        self.finish();
                    }
                } else {
                    self.from_dot.store(false, Ordering::SeqCst);
                    self.begin();
                }
            }
            HotkeyEvent::DictateUp => {
                let held_ms = self.rec.lock().as_ref().map(|r| r.started.elapsed().as_millis());
                match (mode.as_str(), held_ms) {
                    ("hold", Some(_)) => self.finish(),
                    ("both", Some(ms)) if ms >= 400 => self.finish(),
                    _ => {} // toggle, or a quick tap in "both": keep recording until the next press
                }
            }
            HotkeyEvent::Cancel => {
                self.from_dot.store(false, Ordering::SeqCst);
                let taken = self.rec.lock().take(); // release the lock before pill() reads it again
                if let Some(r) = taken {
                    r.stop.store(true, Ordering::SeqCst);
                    self.recording.store(false, Ordering::SeqCst);
                    hotkey::set_recording(false);
                    let _ = r.rec.stop();
                    self.call.lock().self_mic_until = Some(Instant::now() + Duration::from_secs(3));
                    self.pill("cancelled", "", "Cancelled");
                }
            }
            HotkeyEvent::Fix => self.fix_begin(),
            HotkeyEvent::Seen(what) => log::log(format!("input: {what}")),
        }
    }

    /// Click on the desktop icon: start the regular dictation capsule, or stop one this icon started.
    fn dot_click(self: &Arc<Self>) {
        log::log("dot click");
        if self.rec.lock().is_some() {
            self.finish();
        } else {
            self.from_dot.store(true, Ordering::SeqCst);
            self.begin();
        }
    }

    fn begin(self: &Arc<Self>) {
        if self.asr.read().is_none() {
            self.from_dot.store(false, Ordering::SeqCst);
            let msg = match self.status.lock().asr.as_str() {
                "error" => "Speech model failed to load — open Seda",
                _ => "Speech model is still loading…",
            };
            self.pill("error", "", msg);
            return;
        }
        let (exe, title) = win::foreground_app();
        let target = win::foreground();
        let mic = self.settings.read().input_device.clone();
        match audio::start(&mic) {
            Ok(rec) => {
                let app_name = win::friendly_app_name(&exe, &title);
                let live = Arc::new(Mutex::new(LiveText::default()));
                let stop = Arc::new(AtomicBool::new(false));
                let context = Arc::new(Mutex::new(String::new()));
                *self.rec.lock() = Some(ActiveRec {
                    rec,
                    started: Instant::now(),
                    exe,
                    title,
                    target,
                    live: live.clone(),
                    stop: stop.clone(),
                    context: context.clone(),
                });
                self.recording.store(true, Ordering::SeqCst);
                hotkey::set_recording(true);
                self.pill("listening", &app_name, "");
                self.spawn_level_meter(live.clone(), stop.clone());
                self.spawn_live_transcriber(live, stop);
                std::thread::spawn(move || {
                    let text = win::text_before_caret(500);
                    if !text.trim().is_empty() {
                        log::log(format!("read {} chars already in the box", text.chars().count()));
                    }
                    *context.lock() = text;
                });
            }
            Err(e) => {
                self.from_dot.store(false, Ordering::SeqCst);
                self.pill("error", "", format!("Microphone: {e}"));
            }
        }
    }

    fn spawn_level_meter(self: &Arc<Self>, live: Arc<Mutex<LiveText>>, stop: Arc<AtomicBool>) {
        let me = self.clone();
        std::thread::spawn(move || {
            let mut ticks = 0u32;
            while !stop.load(Ordering::SeqCst) && me.recording.load(Ordering::SeqCst) {
                let payload = me
                    .rec
                    .lock()
                    .as_ref()
                    .filter(|r| Arc::ptr_eq(&r.live, &live))
                    .map(|r| (r.rec.level(), r.started.elapsed().as_secs_f32()));
                let Some((level, secs)) = payload else { break };
                let _ = me.app.emit_to("pill", "level", serde_json::json!({ "level": level, "secs": secs }));
                ticks = ticks.wrapping_add(1);
                // Every ~1.5 s while recording, gently re-assert HWND_TOPMOST on the UI thread so a
                // fullscreen app, taskbar, or call bar cannot silently bury the recording capsule.
                if ticks % 45 == 0 {
                    let app = me.app.clone();
                    let _ = me.app.run_on_main_thread(move || {
                        let core = app.state::<Arc<Core>>().inner().clone();
                        if !core.recording.load(Ordering::SeqCst) {
                            return;
                        }
                        if let Some(w) = app.get_webview_window("pill") {
                            if let Ok(h) = w.hwnd() {
                                win::raise_topmost(h.0 as isize);
                            }
                        }
                    });
                }
                std::thread::sleep(Duration::from_millis(33));
            }
        });
    }

    /// While you talk: whenever you pause, transcribe everything up to that pause in the
    /// background. When you stop, only the words after the last pause are left to do.
    fn spawn_live_transcriber(self: &Arc<Self>, live: Arc<Mutex<LiveText>>, stop: Arc<AtomicBool>) {
        const MAX_DICTATION_SECS: u64 = 600; // 10-minute cap prevents a forgotten toggle shortcut from leaking RAM
        let me = self.clone();
        std::thread::spawn(move || {
            // Drop `me.settings.read()` BEFORE calling `me.vocab()` (which also acquires
            // `settings.read()`) — re-entrant read locks on write-preferring parking_lot::RwLock
            // deadlock if any writer queues in between.
            let (language, save_audio) = {
                let s = me.settings.read();
                (s.language.clone(), s.save_audio)
            };
            let vocab = me.vocab();
            let started = Instant::now();
            let mut last_checked_tail = 0usize;
            while !stop.load(Ordering::SeqCst) && me.recording.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(500));
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if started.elapsed() >= Duration::from_secs(MAX_DICTATION_SECS) {
                    log::log("dictation reached 10-minute safety cap; finishing automatically");
                    let fin = me.clone();
                    std::thread::spawn(move || fin.finish());
                    break;
                }
                // Held while transcribing, so finishing waits for a chunk that is in progress. Taken
                // before the recorder, so audio moved out of it is always in `audio` when finishing reads it.
                let mut l = live.lock();
                // Verify this recorder is still OUR dictation session before draining PCM.
                let Some(new) = me
                    .rec
                    .lock()
                    .as_ref()
                    .filter(|r| Arc::ptr_eq(&r.live, &live))
                    .map(|r| r.rec.drain())
                else {
                    break;
                };
                let added = new.len();
                l.audio.extend(new);
                let tail_len = l.audio.len().saturating_sub(l.done);
                if added == 0 || tail_len < last_checked_tail.saturating_add(audio::RATE as usize / 4) {
                    continue;
                }
                last_checked_tail = tail_len;
                let from = l.done;
                // The speech lock is released before the capsule updates. Finishing still waits:
                // this loop holds `l` until the chunk is done.
                let live_hint = l.parts.last().cloned().unwrap_or_default();
                let step = {
                    let guard = me.asr.read();
                    let Some(asr) = guard.as_ref() else { break };
                    // `cut` counts samples from `from`, the start of this tail.
                    let Some(cut) = asr.pause_cut(&l.audio[from..]) else { continue };
                    let t = Instant::now();
                    let spoken = asr.transcribe_with_context(&l.audio[from..from + cut], &language, &vocab, &live_hint);
                    (cut, t.elapsed(), spoken)
                };
                let (cut, took, spoken) = step;
                if !save_audio && from == 0 {
                    // Audio won't be saved to WAV: drop already-transcribed PCM right away to keep RAM tiny.
                    l.audio.drain(..cut);
                    l.dropped_samples += cut;
                } else {
                    l.done += cut;
                }
                last_checked_tail = 0;
                if let Ok(res) = spoken {
                    log::log(format!("live chunk {:.1}s → {} ms (conf {:.2})", cut as f32 / audio::RATE as f32, took.as_millis(), res.conf));
                    if !res.text.trim().is_empty() && !stop.load(Ordering::SeqCst) {
                        l.min_conf = l.min_conf.min(res.conf);
                        l.parts.push(res.text);
                        let shown = l.parts.join(" ");
                        drop(l);
                        me.show_live(&shown);
                    }
                }
            }
        });
    }

    /// Words already heard, shown on the capsule while the key is still held.
    fn show_live(&self, text: &str) {
        if !self.recording.load(Ordering::SeqCst) {
            return;
        }
        let shown = smart::clip(text.trim(), 80);
        if shown.is_empty() {
            return;
        }
        log::log(format!("live text {} chars", shown.chars().count()));
        let _ = self.app.emit_to("pill", "live-text", &shown);
        let generation = self.pill_gen.load(Ordering::SeqCst);
        let app = self.app.clone();
        let _ = self.app.run_on_main_thread(move || {
            let core = app.state::<Arc<Core>>().inner().clone();
            if !core.recording.load(Ordering::SeqCst) || core.pill_gen.load(Ordering::SeqCst) != generation {
                return;
            }
            if let Some(w) = app.get_webview_window("pill") {
                core.style_pill(&w, false);
                core.place_pill(&w, PILL_TEXT);
            }
        });
    }

    fn finish(self: &Arc<Self>) {
        self.from_dot.store(false, Ordering::SeqCst);
        let Some(active) = self.rec.lock().take() else { return };
        active.stop.store(true, Ordering::SeqCst);
        self.recording.store(false, Ordering::SeqCst);
        hotkey::set_recording(false);
        let app_name = win::friendly_app_name(&active.exe, &active.title);
        // Flip the capsule to "Transcribing…" immediately when stopping a non-trivial recording so
        // waiting on an in-flight live chunk or audio stream stop never feels like a UI freeze.
        let showed_transcribing = active.started.elapsed() >= Duration::from_millis(350);
        if showed_transcribing {
            self.pill("transcribing", &app_name, "");
        }
        let rest = match active.rec.stop() {
            Ok(s) => s,
            Err(e) => {
                self.call.lock().self_mic_until = Some(Instant::now() + Duration::from_secs(3));
                return self.pill("error", "", format!("Microphone: {e}"));
            }
        };
        self.call.lock().self_mic_until = Some(Instant::now() + Duration::from_secs(3));
        // What the live transcriber already took from the recorder, then the rest.
        let (samples, dropped_secs, had_live_speech) = {
            let mut l = active.live.lock();
            let mut all = std::mem::take(&mut l.audio);
            all.extend(rest);
            (all, l.dropped_samples as f64 / audio::RATE as f64, !l.parts.is_empty())
        };
        let secs = dropped_secs + samples.len() as f64 / audio::RATE as f64;
        if secs < 0.35 {
            return self.pill("empty", &app_name, "Too short — hold while you talk");
        }
        let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        log::log(format!("recorded {secs:.1}s, level rms {:.4} peak {peak:.4}", audio::rms(&samples)));
        if !had_live_speech {
            if let Some(why) = audio::silence_reason(&samples) {
                return self.pill("error", &app_name, why);
            }
        }
        if !showed_transcribing {
            self.pill("transcribing", &app_name, "");
        }
        let me = self.clone();
        let live = active.live.clone();
        let context = active.context.lock().clone();
        std::thread::spawn(move || me.process(samples, secs, active.exe, active.title, app_name, Some(active.target), Some(live), context));
    }

    /// Speech → text → learned fixes → spoken snippets. Returns (raw, draft, asr ms, min confidence).
    /// `live` holds text already transcribed during recording; only the rest is transcribed here.
    fn transcribe_draft(&self, samples: &[f32], live: Option<Arc<Mutex<LiveText>>>, context: &str) -> Result<(String, String, i64, f32), String> {
        let s = self.settings.read().clone();
        let vocab = self.vocab();
        let t = Instant::now();
        // Waits here if a live chunk is still being transcribed.
        let (start, mut parts, mut min_conf) = match &live {
            Some(l) => {
                let l = l.lock();
                (l.done.min(samples.len()), l.parts.clone(), l.min_conf)
            }
            None => (0, Vec::new(), 1.0),
        };
        let hint = parts.last().map(String::as_str).filter(|p| !p.trim().is_empty()).unwrap_or(context);
        let tail = match self.asr.read().as_ref().map(|a| a.transcribe_with_context(&samples[start..], &s.language, &vocab, hint)) {
            Some(Ok(res)) => {
                if !res.text.trim().is_empty() {
                    min_conf = min_conf.min(res.conf);
                }
                res.text
            }
            Some(Err(e)) => return Err(e.to_string()),
            None => return Err("Speech model not loaded".into()),
        };
        parts.push(tail);
        let raw = asr::collapse_repeats(&parts.into_iter().filter(|p| !p.trim().is_empty()).collect::<Vec<_>>().join(" "));
        if start > 0 {
            log::log(format!("live: {:.1}s already done while talking, {:.1}s left", start as f32 / audio::RATE as f32, (samples.len() - start) as f32 / audio::RATE as f32));
        }
        let asr_ms = t.elapsed().as_millis() as i64;
        if raw.trim().is_empty() {
            return Ok((raw, String::new(), asr_ms, min_conf));
        }
        let fixed = self.store.apply_fixes(&raw);
        let pairs = self.snippet_pairs();
        let refs: Vec<(&str, &str)> = pairs.iter().map(|(say, paste)| (say.as_str(), paste.as_str())).collect();
        Ok((raw, smart::expand_snippets(&fixed, &refs), asr_ms, min_conf))
    }

    /// The Engine test: the same speech, snippets, and cleanup as a dictation, without pasting.
    fn transcribe_and_clean(&self, samples: &[f32], style: &str) -> Result<(String, String, i64, i64), String> {
        let (raw, draft, asr_ms, _) = self.transcribe_draft(samples, None, "")?;
        if draft.trim().is_empty() {
            return Ok((raw, String::new(), asr_ms, 0));
        }
        let s = self.settings.read().clone();
        let quick = finish_sentence(&draft);
        if !s.cleanup {
            return Ok((raw, quick, asr_ms, 0));
        }
        let t = Instant::now();
        let vocab = self.vocab();
        let text = if let Some(cmd) = smart::parse_translate_command(&draft) {
            match self.llm.lock().as_mut() {
                Some(llm) => match llm.translate_dictation(&cmd.body, cmd.lang_name, style, &vocab, s.latin_tech_terms, "") {
                    Ok(tr) if !tr.is_empty() => tr,
                    _ => quick,
                },
                None => quick,
            }
        } else {
            let hints = self.store.top_fixes(15);
            let keep: Vec<String> = self.snippet_pairs().into_iter().map(|(_, paste)| paste).filter(|p| quick.contains(p.as_str())).collect();
            match self.llm.lock().as_mut() {
                Some(llm) => match llm.cleanup(&draft, style, &vocab, s.latin_tech_terms, "", &keep, &hints) {
                    Ok(clean) if !clean.is_empty() => self.store.apply_fixes_preview(&clean),
                    _ => quick,
                },
                None => quick,
            }
        };
        Ok((raw, text, asr_ms, t.elapsed().as_millis() as i64))
    }

    fn snippet_pairs(&self) -> Vec<(String, String)> {
        let s = self.settings.read();
        let mut pairs = Vec::new();
        for (say, paste) in smart::email_phrases(&s.email) {
            pairs.push((say.to_string(), paste));
        }
        for sn in &s.snippets {
            pairs.push((sn.say.clone(), sn.paste.clone()));
        }
        pairs
    }

    /// target: the window that was in front when you started talking; text is pasted only there.
    #[allow(clippy::too_many_arguments)]
    fn process(self: &Arc<Self>, samples: Vec<f32>, secs: f64, exe: String, title: String, app_name: String, target: Option<isize>, live: Option<Arc<Mutex<LiveText>>>, context: String) {
        let s = self.settings.read().clone();
        let style = if s.app_styles { win::style_for(&exe, &title) } else { "" };
        let (raw, draft, asr_ms, asr_conf) = match self.transcribe_draft(&samples, live, &context) {
            Ok(r) => r,
            Err(e) => return self.pill("error", &app_name, e),
        };
        if draft.trim().is_empty() {
            return self.pill("empty", &app_name, "Didn't catch that");
        }
        let quick = finish_sentence(&draft);
        let polish = s.cleanup && (s.polish == "always" || needs_polish(&draft, style, asr_conf));
        let target_hwnd = target.unwrap_or(0);
        let console = win::is_console(target_hwnd);
        let remote = win::is_remote_desktop(&exe, &title, target_hwnd);
        let spreadsheet = win::is_spreadsheet(&exe, &title);
        let draft_has_newline_cue = {
            let low = draft.to_lowercase();
            draft.contains('\n')
                || low.contains("new line")
                || low.contains("new paragraph")
                || low.contains("خط بعد")
                || low.contains("پاراگراف جدید")
                || low.contains("νέα γραμμή")
                || low.contains("νέα παράγραφος")
                || low.contains("nueva línea")
                || low.contains("nuevo párrafo")
                || draft.contains("换行")
        };
        let format_paste = |body: &str| {
            // In spreadsheets (Excel/Sheets), omit the trailing space so cells stay formula-clean
            // and collapse newlines so a single dictation never overwrites rows below.
            let mut out = if spreadsheet || body.ends_with(char::is_whitespace) {
                body.to_string()
            } else {
                // A trailing space, so the next dictation doesn't glue onto this one ("…today.Please").
                format!("{body} ")
            };
            if spreadsheet || console || remote || (!draft_has_newline_cue && style != llm::STYLE_EMAIL && style != llm::STYLE_TICKET) {
                out = out.replace("\r\n", " ").replace(['\r', '\n'], " ");
            }
            out
        };
        let run_cleanup = || -> (Option<String>, i64) {
            let t = Instant::now();
            let vocab = self.vocab();
            let hints = self.store.top_fixes(15);
            let keep: Vec<String> = self.snippet_pairs().into_iter().map(|(_, paste)| paste).filter(|p| quick.contains(p.as_str())).collect();
            let max_clean_chars = draft.chars().count().saturating_mul(2).saturating_add(40);
            let cleaned = match self.llm.try_lock_for(Duration::from_millis(300)) {
                Some(mut guard) => guard.as_mut().and_then(|llm| {
                    match llm.cleanup(&draft, style, &vocab, s.latin_tech_terms, &context, &keep, &hints) {
                        Ok(clean) if !clean.is_empty() && !cleanup_over_truncated(&draft, &clean) => {
                            let with_fixes = self.store.apply_fixes_preview(&clean);
                            if with_fixes.chars().count() <= max_clean_chars {
                                Some(with_fixes)
                            } else {
                                log::log("cleanup rejected: output unexpectedly longer than dictation");
                                None
                            }
                        }
                        Ok(clean) if !clean.is_empty() => {
                            log::log("cleanup rejected: output dropped too much of the speaker's sentence");
                            None
                        }
                        Ok(_) => None,
                        Err(e) => {
                            log::log(format!("cleanup skipped: {e:#}"));
                            None
                        }
                    }
                }),
                None => {
                    log::log("writing AI busy (meeting notes); skipping polish");
                    None
                }
            };
            (cleaned, t.elapsed().as_millis() as i64)
        };
        let do_paste = |body: &str, display: &str, pill_state: &'static str| -> bool {
            let expected = target.map(|h| (h, title.as_str()));
            if let Err(e) = win::paste_for_target(body, remote, expected) {
                self.pill("error", &app_name, e.to_string());
                false
            } else {
                self.pill(pill_state, &app_name, display.to_string());
                true
            }
        };

        let (text, llm_ms) = if let Some(cmd) = smart::parse_translate_command(&draft) {
            // Voice translation ("Translate to <language>: ..."): always translate FIRST and paste
            // once, so the raw "Translate to..." command is never pasted into the user's chat/email.
            if !s.cleanup {
                return self.pill("error", &app_name, "Turn on Writing AI in Settings to use voice translation");
            }
            self.pill("polishing", &app_name, format!("Translating to {}…", cmd.short_name));
            let t = Instant::now();
            let vocab = self.vocab();
            let max_tr_chars = cmd.body.chars().count().saturating_mul(3).saturating_add(80);
            let translated = match self.llm.try_lock_for(Duration::from_secs(2)) {
                Some(mut guard) => match guard.as_mut() {
                    Some(llm) => llm.translate_dictation(&cmd.body, cmd.lang_name, style, &vocab, s.latin_tech_terms, &context).map_err(|e| format!("{e:#}")),
                    None => Err("Writing AI is still starting — try again in a moment".into()),
                },
                None => Err(AI_BUSY.into()),
            };
            let llm_ms = t.elapsed().as_millis() as i64;
            match translated {
                Ok(tr) if !tr.trim().is_empty() && tr.chars().count() <= max_tr_chars => {
                    let final_pasted = format_paste(&tr);
                    do_paste(&final_pasted, &tr, "done");
                    log::log(format!("voice translate → {} ({} ms)", cmd.lang_code, llm_ms));
                    (tr, llm_ms)
                }
                Ok(tr) if !tr.trim().is_empty() => {
                    log::log("voice translate rejected: output unexpectedly longer than dictation");
                    return self.pill("error", &app_name, "Translation looked unexpected — try again");
                }
                Ok(_) => return self.pill("error", &app_name, "Couldn't translate that — try again"),
                Err(e) => return self.pill("error", &app_name, e),
            }
        } else if polish {
            // Always polish BEFORE pasting (single-paste path): never pastes a raw draft and
            // sends Shift+Left to overwrite it, which could eat existing letters in chat boxes,
            // small inputs, Word/Outlook AutoCorrect, Excel cells, or RTL text.
            self.pill("polishing", &app_name, quick.clone());
            let (cleaned, llm_ms) = run_cleanup();
            let final_text = cleaned.unwrap_or_else(|| quick.clone());
            let final_pasted = format_paste(&final_text);
            do_paste(&final_pasted, &final_text, "done");
            (final_text, llm_ms)
        } else {
            let pasted = format_paste(&quick);
            do_paste(&pasted, &quick, "done");
            (quick, 0)
        };
        log::log(format!("dictation {secs:.1}s audio, speech {asr_ms} ms (conf {asr_conf:.2}), cleanup {llm_ms} ms, style '{style}'"));

        let audio_path = if s.save_audio {
            let p = settings::data_dir().join("audio").join(format!("{}.wav", chrono::Local::now().format("%Y%m%d-%H%M%S-%3f")));
            audio::save_wav(&p, &samples).ok().map(|_| p.to_string_lossy().into_owned())
        } else {
            None
        };
        self.store.add_history(&app_name, style, &raw, &text, audio_path.as_deref(), secs, asr_ms, llm_ms);
        let _ = self.app.emit("history-changed", ());
    }

    // ---------- fix my text ----------

    fn fix_begin(self: &Arc<Self>) {
        let hwnd = win::foreground();
        if let Some(w) = self.app.get_webview_window("fix") {
            if w.hwnd().map(|h| h.0 as isize).ok() == Some(hwnd) {
                return; // already open and focused
            }
        }
        let (_, title) = win::foreground_app();
        let Some(text) = win::copy_selection() else {
            return self.pill("error", "", "Select some text first, then press the Fix shortcut");
        };
        let session_epoch = self.fix_gen.fetch_add(1, Ordering::SeqCst) + 1;
        *self.fix.lock() = Some(FixSession { hwnd, title, original: text.clone(), req: 0 });
        if let Some(w) = self.app.get_webview_window("fix") {
            let _ = w.center();
            let _ = w.show();
            let _ = w.set_focus();
        }
        let _ = self.app.emit_to("fix", "fix-open", serde_json::json!({ "original": text, "gen": session_epoch }));
        self.fix_run("grammar".into());
    }

    fn fix_run(self: &Arc<Self>, mode: String) {
        let (session_epoch, req, original) = {
            let mut guard = self.fix.lock();
            let Some(f) = guard.as_mut() else { return };
            f.req += 1;
            (self.fix_gen.load(Ordering::SeqCst), f.req, f.original.clone())
        };
        let me = self.clone();
        std::thread::spawn(move || {
            let still_current = || {
                me.fix_gen.load(Ordering::SeqCst) == session_epoch
                    && me.fix.lock().as_ref().is_some_and(|f| f.req == req)
            };
            // Meeting notes can hold the AI for minutes: say so instead of hanging.
            let Some(mut guard) = me.llm.try_lock_for(Duration::from_secs(2)) else {
                if still_current() {
                    let payload = serde_json::json!({ "mode": mode, "gen": session_epoch, "error": AI_BUSY });
                    let _ = me.app.emit_to("fix", "fix-result", payload);
                }
                return;
            };
            let result = match guard.as_mut() {
                Some(l) => l.rewrite(&original, &mode).map_err(|e| e.to_string()),
                None => Err(match me.status.lock().llm.as_str() {
                    "loading" => "The text AI is still starting — try again in a moment.".to_string(),
                    "off" => "Writing AI is turned off in Settings → Writing AI.".to_string(),
                    _ => "Writing AI isn't running. Check Settings → Advanced → Engine.".to_string(),
                }),
            };
            if !still_current() {
                return;
            }
            let payload = match result {
                Ok(t) => serde_json::json!({ "mode": mode, "gen": session_epoch, "text": t }),
                Err(e) => serde_json::json!({ "mode": mode, "gen": session_epoch, "error": e }),
            };
            let _ = me.app.emit_to("fix", "fix-result", payload);
        });
    }

    fn fix_close(self: &Arc<Self>, paste: Option<String>) {
        self.fix_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(w) = self.app.get_webview_window("fix") {
            let _ = w.hide();
        }
        if let Some(f) = self.fix.lock().take() {
            let me = self.clone();
            // Run focus + delayed paste off the UI thread so the WebView event loop never blocks,
            // and verify the target window actually regained focus before sending Ctrl+V.
            std::thread::spawn(move || {
                win::focus(f.hwnd);
                if let Some(text) = paste {
                    std::thread::sleep(Duration::from_millis(150));
                    let remote = win::is_remote_desktop_hwnd(f.hwnd);
                    if let Err(e) = win::paste_for_target(&text, remote, Some((f.hwnd, f.title.as_str()))) {
                        me.pill("error", "", e.to_string());
                    }
                }
            });
        }
    }
}

/// Words that mean the speaker corrected themselves or hesitated: these always go through the AI.
const CORRECTION_CUES: &[&str] = &[
    "no wait", "wait no", "i mean", "actually", "sorry", "scratch that", "um", "uh",
    "نه ببخشید", "ببخشید", "نه نه", "یعنی نه", "اصلا", "اصلاً", "آهان", "نه صبر کن", "اممم", "یعنی",
    // Greek self-corrections & fillers
    "όχι περίμενε", "περίμενε", "εννοώ", "συγγνώμη", "βασικά", "δηλαδή", "άσε", "όχι όχι",
    // Other supported languages: the most common "I mean / no wait / sorry" words.
    "no espera", "perdón", "perdona", "quiero decir", "mejor dicho", "o sea", "en realidad",
    "non attends", "pardon", "je veux dire", "nein warte", "ich meine",
    "não espera", "desculpa", "quer dizer", "нет подожди", "то есть", "извините", "لا انتظر", "أقصد", "عفوا",
    "नहीं रुको", "मतलब", "不对", "我是说", "等一下", "不好意思", "算了", "其实", "就是说", "いや", "じゃなくて",
];

/// Shown when the writing AI is busy with something long (meeting notes).
const AI_BUSY: &str = "Seda is writing meeting notes right now. Try again in a minute.";

/// Below this Whisper confidence, "smart" polish automatically invokes the writing AI so
/// genuinely uncertain or garbled speech gets repaired from sentence context, without slowing down
/// or waking the 5 GB writing AI on clean/lightly accented sentences (typically 0.76–0.98 conf).
const SMART_POLISH_CONF_BELOW: f32 = 0.74;

/// "Smart" polish: the writing AI runs when it changes something that matters — a
/// self-correction or filler words, a long email/ticket that needs layout, or lower Whisper
/// confidence (typical of accented speech, tricky homophones, or background noise).
fn needs_polish(text: &str, style: &str, asr_conf: f32) -> bool {
    let words = text.split_whitespace().count();
    let long_formatted = (style == llm::STYLE_EMAIL || style == llm::STYLE_TICKET) && (words > 30 || text.chars().count() > 160);
    asr_conf < SMART_POLISH_CONF_BELOW || long_formatted || has_correction_cue(text)
}

/// Guard against an LLM silently dropping a clause (e.g. "Please tell me it's working fine" -> "It's working fine.")
/// when the speaker did NOT use a self-correction or filler cue.
fn cleanup_over_truncated(draft: &str, clean: &str) -> bool {
    let d = draft.trim().chars().count();
    let c = clean.trim().chars().count();
    d >= 20 && !has_correction_cue(draft) && c.saturating_mul(100) < d.saturating_mul(60)
}

fn has_correction_cue(text: &str) -> bool {
    // Whole-word match: " um " must not match "summer".
    let padded: String = format!(" {} ", text.to_lowercase())
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '\u{200c}' { c } else { ' ' })
        .collect();
    let padded = padded.split_whitespace().collect::<Vec<_>>().join(" ");
    let padded = format!(" {padded} ");
    // Chinese and Japanese don't put spaces between words: plain substring match for CJK cues
    // even when Whisper inserts spaces or English words in the same sentence.
    let is_cjk = |ch: char| matches!(ch, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}');
    CORRECTION_CUES
        .iter()
        .any(|c| padded.contains(&format!(" {c} ")) || (c.chars().any(is_cjk) && text.contains(c)))
}

/// Light touch without the AI: capitalize first letter (any cased Unicode script) and close with
/// the script's natural sentence stop (respecting Greek `;` question mark and Chinese `。`).
fn finish_sentence(text: &str) -> String {
    let t = text.trim();
    if t.is_empty() {
        return String::new();
    }
    let mut out: String = match t.chars().next() {
        Some(c) if c.is_lowercase() => c.to_uppercase().to_string() + &t[c.len_utf8()..],
        _ => t.to_string(),
    };
    let has_greek = out.chars().any(|c| matches!(c, '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}'));
    let ends_greek_q = has_greek && out.ends_with([';', '\u{037E}']);
    if !ends_greek_q && !out.ends_with(['.', '!', '?', '؟', '…', ':', '。', '！', '？', '؛', '।']) {
        let ends_cjk = out.chars().last().is_some_and(|c| matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}'));
        out.push(if ends_cjk { '。' } else { '.' });
    }
    out
}

// ---------- commands ----------

#[tauri::command]
fn get_settings(core: CoreState) -> Settings {
    core.settings.read().clone()
}

/// Change ONE setting. The window sends only the field that changed, and it's merged into the
/// backend's current settings: a stale copy in the window can never overwrite model paths that
/// setup filled in meanwhile (that bug made both models "not downloaded" right after setup).
#[tauri::command]
fn update_setting(core: CoreState, window: tauri::WebviewWindow, key: String, value: serde_json::Value) -> Result<Settings, String> {
    only(&window, "main")?;
    let _guard = core.settings_lock.lock();
    let mut json = serde_json::to_value(core.settings.read().clone()).map_err(|e| e.to_string())?;
    let obj = json.as_object_mut().ok_or("settings are not an object")?;
    if !obj.contains_key(&key) {
        return Err(format!("unknown setting {key}"));
    }
    // Engine and model paths decide what program Seda runs: only canonical non-symlink files inside
    // Seda's own models folder (or bundled llama\ in Store builds) are accepted and persisted.
    let value = if matches!(key.as_str(), "whisper_model" | "llm_model" | "llm_server") {
        let p = value.as_str().unwrap_or_default();
        if p.is_empty() {
            value
        } else {
            let Some(canon) = setup::resolve_model_path(p, key == "llm_server") else {
                return Err(format!("Choose a file inside {}", setup::models_dir().display()));
            };
            serde_json::Value::String(canon)
        }
    } else {
        value
    };
    // Custom templates go into the prompts: keep them within the limits that protect the context.
    let value = if key == "templates" {
        let list: Vec<templates::Template> = serde_json::from_value(value).map_err(|e| format!("bad value for templates: {e}"))?;
        serde_json::to_value(templates::clean(list)).map_err(|e| e.to_string())?
    } else {
        value
    };
    obj.insert(key.clone(), value);
    let next: Settings = serde_json::from_value(json).map_err(|e| format!("bad value for {key}: {e}"))?;
    log::log(format!("setting {key} changed"));
    apply_settings(&core, next)?;
    Ok(core.settings.read().clone())
}

fn apply_settings(core: &CoreState, mut settings: Settings) -> Result<(), String> {
    // A new language may need the other speech model (Persian vs multilingual).
    let language_changed = core.settings.read().language != settings.language;
    if language_changed {
        match setup::speech_model_for(&settings.language) {
            Some(p) => settings.whisper_model = p,
            None => settings.onboarded = false, // setup downloads it, with this language preselected
        }
    }
    let (reload_asr, reload_llm, idle_changed, call_detect_changed, old_templates, sync_turned_on, sync_cfg_changed) = {
        let old = core.settings.read();
        (
            old.whisper_model != settings.whisper_model,
            old.llm_model != settings.llm_model || old.llm_server != settings.llm_server || old.cleanup != settings.cleanup,
            old.idle_dot != settings.idle_dot || old.pill_position != settings.pill_position,
            old.meeting_detect != settings.meeting_detect || old.meeting_apps != settings.meeting_apps,
            if old.templates != settings.templates { Some(old.templates.clone()) } else { None },
            !old.sync_enabled && settings.sync_enabled,
            old.sync_enabled != settings.sync_enabled || old.sync_client_id != settings.sync_client_id,
        )
    };
    if let Some(prev_tpls) = old_templates.as_ref() {
        sync::track_template_changes(&core.store, prev_tpls, &settings.templates);
    }
    settings.save().map_err(|e| e.to_string())?;
    hotkey::set_bindings(settings.dictate_binding.clone(), settings.fix_binding.clone());
    sync_autostart(&core.app, settings.autostart);
    *core.settings.write() = settings;
    let _ = core.app.emit("settings-changed", ());
    if sync_cfg_changed {
        core.emit_sync_status();
    }
    if old_templates.is_some() || sync_turned_on {
        core.inner().schedule_sync();
    }
    if call_detect_changed {
        // Switching "When a call starts" (e.g. Ask -> Record automatically, or -> Off) or
        // toggling call apps must take effect immediately even if a call is already active.
        let hide_card = {
            let mut c = core.call.lock();
            c.dismissed.clear();
            c.asking.take().is_some()
        };
        if hide_card || core.settings.read().meeting_detect == "off" {
            core.call_card("hidden", "");
        }
        detect::reset_tracking();
        let c = core.inner().clone();
        std::thread::spawn(move || watch_calls_once(&c));
    }
    if reload_asr {
        core.load_asr();
    }
    if reload_llm {
        core.load_llm();
    }
    if idle_changed && core.rec.lock().is_none() {
        let generation = core.pill_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let c = core.inner().clone();
        std::thread::spawn(move || c.rest_pill(generation));
    }
    Ok(())
}

/// Settings is recording a new shortcut: let every key and button through untouched meanwhile.
/// Shortcut pressed while a Seda window has focus: "down", "up" or "cancel".
#[tauri::command]
fn local_hotkey(window: tauri::WebviewWindow, event: String) -> Result<(), String> {
    only(&window, "main")?;
    hotkey::local(&event);
    Ok(())
}

/// Click the on-screen icon: start the regular dictation capsule, or stop one that icon started.
#[tauri::command]
fn dot_click(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "pill")?;
    core.inner().dot_click();
    Ok(())
}

/// Drag the circle. `dx` and `dy` are CSS pixels since the last move (the webview's own pixels).
#[tauri::command]
fn dot_nudge(window: tauri::WebviewWindow, dx: f64, dy: f64) -> Result<(), String> {
    only(&window, "pill")?;
    if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
        return Ok(());
    }
    let scale = window.scale_factor().unwrap_or(1.0);
    let pos = window.outer_position().map_err(|e| e.to_string())?;
    let x = pos.x.saturating_add((dx * scale).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32);
    let y = pos.y.saturating_add((dy * scale).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32);
    window.set_position(tauri::PhysicalPosition::new(x, y)).map_err(|e| e.to_string())
}

/// Remember where the circle was dropped, so the next launch puts it back.
#[tauri::command]
fn dot_save(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "pill")?;
    let _guard = core.settings_lock.lock();
    let pos = window.outer_position().map_err(|e| e.to_string())?;
    let mut s = core.settings.write();
    s.dot_x = Some(pos.x);
    s.dot_y = Some(pos.y);
    s.save().map_err(|e| e.to_string())
}

/// Commands that act on your screen or microphone may only come from the window they belong to.
fn only(window: &tauri::WebviewWindow, label: &str) -> Result<(), String> {
    if window.label() == label { Ok(()) } else { Err(format!("not allowed from the {} window", window.label())) }
}

// ---------- updates ----------

#[tauri::command]
fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
fn is_store_build() -> bool {
    update::is_store_managed()
}

#[tauri::command]
fn update_status() -> Option<update::UpdateInfo> {
    update::available()
}

#[tauri::command(async)]
async fn update_check(app: AppHandle) -> Result<Option<update::UpdateInfo>, String> {
    update::check(&app).await
}

#[tauri::command(async)]
async fn update_install(app: AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    update::install(&app).await
}

fn system_exe(rel: &str) -> std::path::PathBuf {
    std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join(rel)
}

#[tauri::command]
fn set_hotkeys_paused(window: tauri::WebviewWindow, paused: bool) -> Result<(), String> {
    only(&window, "main")?;
    log::log(format!("hotkeys paused: {paused}"));
    hotkey::set_paused(paused);
    Ok(())
}

#[tauri::command]
fn get_status(core: CoreState) -> Status {
    core.status.lock().clone()
}

#[tauri::command]
fn reload_models(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    core.load_asr();
    core.load_llm();
    Ok(())
}

#[tauri::command]
fn history(core: CoreState, window: tauri::WebviewWindow, limit: i64) -> Result<Vec<store::HistoryItem>, String> {
    only(&window, "main")?;
    Ok(core.store.history(limit))
}

#[tauri::command]
fn correct_history(core: CoreState, window: tauri::WebviewWindow, id: i64, text: String) -> Result<Vec<(String, String)>, String> {
    only(&window, "main")?;
    let learned = core.store.correct(id, &text);
    if !learned.is_empty() {
        core.inner().schedule_sync();
    }
    Ok(learned)
}

#[tauri::command]
fn delete_history(core: CoreState, window: tauri::WebviewWindow, id: i64) -> Result<(), String> {
    only(&window, "main")?;
    core.store.delete_history(id);
    Ok(())
}

#[tauri::command]
fn vocab_list(core: CoreState, window: tauri::WebviewWindow) -> Result<Vec<String>, String> {
    only(&window, "main")?;
    Ok(core.store.vocab())
}

#[tauri::command]
fn vocab_add(core: CoreState, window: tauri::WebviewWindow, term: String) -> Result<(), String> {
    only(&window, "main")?;
    if !term.trim().is_empty() {
        core.store.add_vocab(&term);
        core.inner().schedule_sync();
    }
    Ok(())
}

#[tauri::command]
fn vocab_remove(core: CoreState, window: tauri::WebviewWindow, term: String) -> Result<(), String> {
    only(&window, "main")?;
    core.store.remove_vocab(&term);
    core.inner().schedule_sync();
    Ok(())
}

#[tauri::command]
fn fixes_list(core: CoreState, window: tauri::WebviewWindow) -> Result<Vec<store::Fix>, String> {
    only(&window, "main")?;
    Ok(core.store.fixes())
}

#[tauri::command]
fn fix_add(core: CoreState, window: tauri::WebviewWindow, wrong: String, right: String) -> Result<(), String> {
    only(&window, "main")?;
    if !wrong.trim().is_empty() {
        core.store.add_fix(&wrong, &right);
        core.inner().schedule_sync();
    }
    Ok(())
}

#[tauri::command]
fn fix_remove(core: CoreState, window: tauri::WebviewWindow, wrong: String) -> Result<(), String> {
    only(&window, "main")?;
    core.store.remove_fix(&wrong);
    core.inner().schedule_sync();
    Ok(())
}

#[tauri::command]
fn training_stats(core: CoreState, window: tauri::WebviewWindow) -> Result<store::TrainingStats, String> {
    only(&window, "main")?;
    Ok(core.store.training_stats())
}

#[tauri::command]
fn open_data_folder(window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    let _ = std::process::Command::new(system_exe("explorer.exe")).arg(settings::data_dir()).spawn();
    Ok(())
}

#[derive(Serialize)]
struct TestResult {
    raw: String,
    text: String,
    asr_ms: i64,
    llm_ms: i64,
    secs: f64,
}

/// Run a WAV file through the full dictation pipeline without pasting (Engine → Test).
#[tauri::command]
async fn test_file(core: State<'_, Arc<Core>>, window: tauri::WebviewWindow, path: String, style: String) -> Result<TestResult, String> {
    only(&window, "main")?;
    let path = path.trim().trim_matches('"').to_string();
    if !setup::is_local_drive_path(&path) {
        return Err("Pick a local .wav file on this PC (network paths aren't allowed)".into());
    }
    if !std::path::Path::new(&path).extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")) {
        return Err("Pick a local .wav file on this PC".into());
    }
    // Check symlink metadata BEFORE canonicalize() so a symlink pointing to a UNC/SMB share cannot
    // trigger an outbound SMB open or NTLM handshake.
    let meta = std::fs::symlink_metadata(&path).map_err(|_| "Couldn't read the WAV file".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("Pick a regular local .wav file on this PC".into());
    }
    let canon = std::fs::canonicalize(&path).map_err(|_| "Couldn't read the WAV file".to_string())?;
    if !setup::is_local_drive_path(&canon.to_string_lossy()) {
        return Err("Pick a local .wav file on this PC (network paths aren't allowed)".into());
    }
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let samples = audio::load_wav(&canon.to_string_lossy()).map_err(|_| "Couldn't read the WAV file".to_string())?;
        let secs = samples.len() as f64 / audio::RATE as f64;
        let (raw, text, asr_ms, llm_ms) = core.transcribe_and_clean(&samples, &style)?;
        Ok(TestResult { raw, text, asr_ms, llm_ms, secs })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn fix_rewrite(core: CoreState, window: tauri::WebviewWindow, mode: String) {
    if only(&window, "fix").is_err() {
        return;
    }
    core.inner().fix_run(mode);
}

#[tauri::command]
fn fix_accept(core: CoreState, window: tauri::WebviewWindow, text: String) {
    if only(&window, "fix").is_err() {
        return;
    }
    core.inner().fix_close(Some(text));
}

#[tauri::command]
fn fix_cancel(core: CoreState, window: tauri::WebviewWindow) {
    if only(&window, "fix").is_err() {
        return;
    }
    core.inner().fix_close(None);
}

/// Current pill state so the pill WebView syncs immediately after cold boot or reload.
#[tauri::command]
fn get_pill_state(core: CoreState) -> PillState {
    core.pill_state.lock().clone()
}

/// True when Windows Task Manager / Startup Apps has externally disabled Seda's startup entry.
#[tauri::command]
fn autostart_blocked() -> bool {
    if update::is_store_managed() {
        return false;
    }
    win::is_autostart_blocked_by_windows()
}

/// Opens Windows Settings → Apps → Startup so Microsoft Store or Windows users can manage startup directly.
#[tauri::command]
fn open_startup_settings(window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    let _ = std::process::Command::new(system_exe("explorer.exe")).arg("ms-settings:startupapps").spawn();
    Ok(())
}

/// Live Microsoft Store StartupTask state ("enabled" | "disabled" | "disabled_by_user" | "unavailable").
/// Async: WinRT `IAsyncOperation::get()` blocks via WaitForSingleObject and must not run on the STA UI thread.
#[tauri::command(async)]
fn startup_state() -> String {
    if !update::is_store_managed() {
        return "unavailable".into();
    }
    win::store_startup_state()
}

/// Toggle the Microsoft Store StartupTask ("SedaStartup") directly in-app via WinRT.
/// Async so WinRT `.get()` never deadlocks the WebView2 STA thread.
#[tauri::command(async)]
fn set_store_startup(window: tauri::WebviewWindow, enable: bool) -> Result<String, String> {
    only(&window, "main")?;
    if !update::is_store_managed() {
        return Err("Only available in Microsoft Store builds".into());
    }
    let state = win::set_store_startup(enable)?;
    log::log(format!("store startup set({enable}) -> {state}"));
    Ok(state)
}

/// Builds run straight from cargo's target folder (it has a `build` dir next to the exe).
fn is_dev_build() -> bool {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("build").is_dir())).unwrap_or(true)
}

fn sync_autostart(app: &AppHandle, on: bool) {
    use tauri_plugin_autostart::ManagerExt;
    // Microsoft Store MSIX builds declare `windows.startupTask` in AppxManifest.xml so Windows
    // manages startup cleanly across updates without pointing HKCU\Run at a versioned WindowsApps path.
    if is_dev_build() || update::is_store_managed() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        match win::sync_windows_autostart(&exe, on) {
            Ok(()) => {
                log::log(format!("autostart {}: {}", if on { "enabled" } else { "disabled" }, exe.display()));
                return;
            }
            Err(e) => {
                log::log(format!("direct autostart sync failed ({e}); falling back to plugin"));
            }
        }
    }
    let launcher = app.autolaunch();
    let res = if on { launcher.enable() } else { launcher.disable() };
    if let Err(e) = res {
        log::log(format!("autostart plugin failed: {e}"));
    }
}

// ---------- first-run setup ----------

#[derive(Serialize)]
struct SetupInfo {
    hardware: setup::Hardware,
    packs: std::collections::BTreeMap<&'static str, Vec<setup::ItemStatus>>,
    models_dir: String,
}

#[tauri::command]
async fn setup_info(language: String) -> Result<SetupInfo, String> {
    tauri::async_runtime::spawn_blocking(move || SetupInfo {
        hardware: setup::hardware(),
        packs: ["full", "light", "speech"].into_iter().map(|p| (p, setup::status(p, &language))).collect(),
        models_dir: setup::models_dir().to_string_lossy().into_owned(),
    })
    .await
    .map_err(|e| format!("Could not check hardware: {e}"))
}

/// Download what's missing for `pack`, then point Seda at the models and (re)start them.
/// Emits "setup-progress" {id, done, total} and finally "setup-done" {ok, error}.
#[tauri::command]
fn setup_download(core: CoreState, window: tauri::WebviewWindow, pack: String) -> Result<(), String> {
    only(&window, "main")?;
    if core.downloading_setup.swap(true, Ordering::SeqCst) {
        return Ok(());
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
        let language = core.settings.read().language.clone();
        let result = setup::download_missing(&pack, &language, &|id, done, total| {
            let _ = app.emit("setup-progress", serde_json::json!({ "id": id, "done": done, "total": total }));
        });
        if let Err(e) = &result {
            log::log(format!("setup failed: {e:#}"));
            let _ = app.emit("setup-done", serde_json::json!({ "ok": false, "error": format!("{e:#}") }));
            return;
        }
        let (speech, server, llm) = setup::resolved_paths(&pack, &language);
        let settings = {
            let _guard = core.settings_lock.lock();
            let mut s = core.settings.write();
            s.whisper_model = speech;
            s.cleanup = pack != "speech";
            if pack != "speech" {
                s.llm_server = server;
                s.llm_model = llm;
            }
            let _ = s.save();
            s.clone()
        };
        log::log(format!("setup complete ({pack}, language {})", settings.language));
        let _ = app.emit("settings-changed", ()); // the window must pick up the new model paths
        core.load_asr();
        core.load_llm();
        let _ = app.emit("setup-done", serde_json::json!({ "ok": true }));
    });
    Ok(())
}

#[tauri::command]
fn setup_cancel(window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    setup::CANCEL.store(true, Ordering::SeqCst);
    Ok(())
}

/// Microphone check during setup: emits "mic-level" while running.
#[tauri::command]
fn mic_test_start(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    let epoch = core.mic_test_gen.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(prev) = core.mic_test.lock().take() {
        let _ = prev.stop();
    }
    let mic = core.settings.read().input_device.clone();
    let rec = audio::start(&mic).map_err(|e| e.to_string())?;
    *core.mic_test.lock() = Some(rec);
    let core = core.inner().clone();
    std::thread::spawn(move || loop {
        if core.mic_test_gen.load(Ordering::SeqCst) != epoch {
            break;
        }
        let level = match core.mic_test.lock().as_ref() {
            Some(r) => r.level(),
            None => break,
        };
        let _ = core.app.emit("mic-level", level);
        std::thread::sleep(Duration::from_millis(50));
    });
    Ok(())
}

/// Test mode only (SEDA_TEST_INPUT=1): show the pill in a given state without a key press.
#[tauri::command]
fn test_pill(core: CoreState, state: String) {
    // Only in builds made with `--features test-hooks`, never in the public installer.
    if !cfg!(feature = "test-hooks") || std::env::var("SEDA_TEST_INPUT").as_deref() != Ok("1") {
        return;
    }
    let s: &'static str = match state.as_str() {
        "listening" => "listening",
        "transcribing" => "transcribing",
        "done" => "done",
        _ => "error",
    };
    core.pill(s, "Test", "پیام آزمایشی");
}

#[tauri::command]
fn list_mics() -> Vec<String> {
    audio::input_devices()
}

/// Windows' microphone privacy page ("Let desktop apps access your microphone").
#[tauri::command]
fn open_mic_privacy(window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    let _ = std::process::Command::new(system_exe("explorer.exe")).arg("ms-settings:privacy-microphone").spawn();
    Ok(())
}

#[tauri::command]
fn mic_test_stop(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    core.mic_test_gen.fetch_add(1, Ordering::SeqCst);
    if let Some(r) = core.mic_test.lock().take() {
        let _ = r.stop();
        core.call.lock().self_mic_until = Some(Instant::now() + Duration::from_secs(3));
    }
    Ok(())
}

/// Scrub sensitive query-string capability tokens (`tempauth=`, `sig=`, `access_token=`, etc.)
/// if any ever appeared in log lines before copying diagnostics to the clipboard.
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

/// Case-insensitive redaction of the Windows profile path in normal (`C:\Users\<name>`),
/// ConsentStore registry (`c:#users#<name>`), forward-slash (`C:/Users/<name>`), and NT device
/// (`\Device\HarddiskVolumeN\Users\<name>`) formats so diagnostics never leak Windows usernames.
fn redact_home_paths(report: &str, home: &str) -> String {
    fn replace_ci(input: &str, needle: &str, repl: &str) -> String {
        if needle.is_empty() {
            return input.to_string();
        }
        let hay_chars: Vec<char> = input.chars().collect();
        let hay_low: Vec<char> = hay_chars.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
        let ndl: Vec<char> = needle.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect();
        let mut out = String::with_capacity(input.len());
        let mut i = 0;
        while i < hay_chars.len() {
            if i + ndl.len() <= hay_low.len() && hay_low[i..i + ndl.len()] == ndl[..] {
                out.push_str(repl);
                i += ndl.len();
            } else {
                out.push(hay_chars[i]);
                i += 1;
            }
        }
        out
    }
    let trimmed = home.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return redact_url_tokens(report);
    }
    let hash_form = trimmed.replace('\\', "#");
    let slash_form = trimmed.replace('\\', "/");
    let mut out = replace_ci(report, trimmed, "~");
    out = replace_ci(&out, &hash_form, "~");
    out = replace_ci(&out, &slash_form, "~");
    // Also redact drive-less profile suffixes used in NT device paths (`\Device\HarddiskVolume3\Users\<name>`).
    if let Some(drive_less) = trimmed.get(2..).filter(|s| s.starts_with('\\') || s.starts_with('/')) {
        let dl_bs = drive_less.replace('/', "\\");
        let dl_sl = drive_less.replace('\\', "/");
        let dl_hash = dl_bs.replace('\\', "#");
        out = replace_ci(&out, &dl_bs, "\\~");
        out = replace_ci(&out, &dl_sl, "/~");
        out = replace_ci(&out, &dl_hash, "#~");
    }
    redact_url_tokens(&out)
}

/// Everything needed to debug a problem on someone else's PC, as text to paste.
#[tauri::command]
fn diagnostics(core: CoreState, window: tauri::WebviewWindow) -> Result<String, String> {
    only(&window, "main")?;
    let s = core.settings.read().clone();
    let hw = setup::hardware();
    let status = core.status.lock().clone();
    let gpu = core.asr.read().as_ref().map(|a| if a.gpu { "GPU" } else { "CPU" }).unwrap_or("not loaded");
    let log = std::fs::read_to_string(settings::data_dir().join("seda.log")).unwrap_or_default();
    let tail: Vec<&str> = log.lines().rev().take(80).collect::<Vec<_>>().into_iter().rev().collect();
    let monitors = core
        .app
        .available_monitors()
        .map(|ms| ms.iter().map(|m| format!("{}x{}@{:.2}", m.size().width, m.size().height, m.scale_factor())).collect::<Vec<_>>().join(", "))
        .unwrap_or_default();
    let report = format!(
        "Seda {} diagnostics\nexe: {}\ngpu: {} (vram {:.1} GB, integrated {}) · ram {:.0} GB · monitors: {}\n\
         speech: {} on {} {}\nwriting AI: {} {}\nbindings: dictate {:?} / fix {:?} · mode {} · language {} · cleanup {} · polish {}\n\
         calls: detect {} ({} apps) · keep_audio {} · sounds {} ({})\n\
         models: {} | {} | {}\nonboarded: {}\n--- calls ---\n{}\n--- log ---\n{}",
        env!("CARGO_PKG_VERSION"),
        std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default(),
        hw.gpu, hw.vram_gb, hw.integrated, hw.ram_gb, monitors,
        status.asr, gpu, status.asr_error.unwrap_or_default(),
        status.llm, status.llm_error.unwrap_or_default(),
        s.dictate_binding, s.fix_binding, s.dictate_mode, s.language, s.cleanup, s.polish,
        s.meeting_detect, s.meeting_apps.len(), s.keep_meeting_audio, s.sounds, s.sound_volume,
        s.whisper_model, s.llm_server, s.llm_model, s.onboarded,
        if s.meeting_detect == "off" { "(call detection disabled)".to_string() } else { detect::report() },
        tail.join("\n")
    );
    // Shared with whoever helps: hide the Windows user name in paths and any URL tokens.
    Ok(match dirs::home_dir() {
        Some(home) => redact_home_paths(&report, &home.display().to_string()),
        None => redact_url_tokens(&report),
    })
}

// ---------- meetings ----------

/// Async: opening the mic and every speaker takes a second or two and must not freeze the window.
#[tauri::command(async)]
fn meeting_start(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    start_meeting(core.inner())
}

/// Continue a stopped meeting: same transcript, clock and notepad; notes are rewritten at the end.
/// Async for the same reason as meeting_start.
#[tauri::command(async)]
fn meeting_resume(core: CoreState, window: tauri::WebviewWindow, id: i64) -> Result<(), String> {
    only(&window, "main")?;
    let m = core.store.meeting(id).ok_or("Meeting not found")?;
    let segments: Vec<meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
    let (parts, until) = saved_parts(&m.parts);
    let resume = meeting::Resume { id, offset: m.secs as f32, segments, my_notes: m.my_notes, parts, until };
    start_meeting_with(core.inner(), Some(resume))
}

fn start_meeting(core: &Arc<Core>) -> Result<(), String> {
    start_meeting_with(core, None)
}

fn start_meeting_with(core: &Arc<Core>, resume: Option<meeting::Resume>) -> Result<(), String> {
    let mut m = core.meeting.lock();
    if m.is_some() {
        return Ok(());
    }
    if core.asr.read().is_none() {
        return Err("The speech model isn't ready yet".into());
    }
    *m = Some(meeting::Meeting::start(core.clone(), resume).map_err(|e| e.to_string())?);
    let _ = core.app.emit("meeting-state", true);
    Ok(())
}

/// Stops the meeting, saves the transcript and starts writing the notes in the background.
/// Async: finishing the last transcription takes a few seconds and must not freeze the window.
#[tauri::command(async)]
fn meeting_stop(core: CoreState, window: tauri::WebviewWindow) -> Result<Option<i64>, String> {
    only(&window, "main")?;
    Ok(stop_meeting(core.inner()))
}

fn stop_meeting(core: &Arc<Core>) -> Option<i64> {
    let m = core.meeting.lock().take()?;
    {
        // Stopped while the call goes on: don't offer to record that same call again.
        let enabled = core.settings.read().meeting_apps.clone();
        let mut c = core.call.lock();
        c.linked = None;
        c.dismissed = detect::active(&enabled).iter().map(|a| a.id).collect();
    }
    let (secs, id) = (m.offset as f64 + m.started.elapsed().as_secs_f64(), m.id);
    let notepad = m.my_notes.clone();
    let _ = core.app.emit("meeting-state", false);
    let (mut segs, live, appt) = m.stop();
    let mine = notepad.lock().clone();
    let user_name = core.settings.read().user_name.clone();
    let roster = meeting::analyze_participants(&segs, &user_name, &appt.people);
    for seg in &mut segs {
        if seg.who != "You" {
            let leaked_self = roster.my_aliases.iter().any(|a| a.eq_ignore_ascii_case(seg.who.trim()));
            if leaked_self {
                seg.who = "Them".into();
            }
            seg.who = smart::label_who(&seg.who, &roster.others);
        }
    }
    let transcript = serde_json::to_string(&segs).unwrap_or_default();
    // The row has existed since the start (checkpointed while recording). A resumed meeting grows;
    // its notes are rewritten below either way.
    core.store.update_meeting_recording(id, secs, &transcript, &mine);
    core.store.set_meeting_notes(id, "", "");
    core.store.set_meeting_live(id, false);
    if !appt.subject.is_empty() || !roster.others.is_empty() {
        // The title stays empty until the notes are written, so the page still shows that it is working.
        // The calendar subject is stored separately and the list uses it as the name in the meantime.
        core.store.set_meeting_meta(id, &roster.others.join(" | "), &appt.subject);
    }
    log::log(format!("meeting saved: {:.0} min, {} lines", secs / 60.0, segs.len()));
    let _ = core.app.emit("meetings-changed", ());
    let c = core.clone();
    std::thread::spawn(move || write_meeting_notes(&c, id, Some(live)));
    Some(id)
}

// ---------- call detection ----------

impl Core {
    /// The small "call detected" card in the bottom-right corner. `state`: detected | recording |
    /// ended | hidden.
    fn call_card(&self, state: &str, app: &str) {
        {
            let mut c = self.call.lock();
            c.card_state = state.to_string();
            c.card_app = app.to_string();
        }
        let _ = self.app.emit_to("call", "call", serde_json::json!({ "state": state, "app": app }));
        let hide = state == "hidden";
        let app_handle = self.app.clone();
        let _ = self.app.run_on_main_thread(move || {
            let core = app_handle.state::<Arc<Core>>().inner().clone();
            let Some(w) = app_handle.get_webview_window("call") else { return };
            let Ok(h) = w.hwnd() else { return };
            let hwnd = h.0 as isize;
            if hide {
                return win::hide(hwnd);
            }
            win::make_overlay(hwnd, false);
            win::round_corners(hwnd, true);
            if let Some(bounds) = win::target_monitor_bounds(hwnd) {
                let scale = core.scale_for_bounds(bounds, &w);
                let pw = (340.0 * scale).round() as i32;
                let ph = (84.0 * scale).round() as i32;
                let margin = (16.0 * scale).round() as i32;
                let (x, y) = win::clamp_to_rect(
                    bounds.work_right - pw - margin,
                    bounds.work_bottom - ph - margin,
                    pw,
                    ph,
                    bounds.work_left,
                    bounds.work_top,
                    bounds.work_right,
                    bounds.work_bottom,
                );
                win::place_topmost_overlay(hwnd, x, y, pw, ph);
            } else {
                win::show_no_activate(hwnd);
            }
        });
    }
}

/// Poll every 1.5 s during an active call or meeting (for crisp hang-up stop), and 2.5 s when idle
/// to cut background Windows Core Audio polling overhead by 40%.
const CALL_POLL: Duration = Duration::from_millis(1500);
const CALL_POLL_IDLE: Duration = Duration::from_millis(2500);
const ASR_STATE_IDLE_EVICT: Duration = Duration::from_secs(60);

/// Is a call app using the microphone? Then ask (or just start), and stop a meeting
/// that was started for a call once that call has ended. Also evicts Whisper's ~900 MB
/// decode state after 60 s idle so background RAM stays lean.
fn watch_calls(core: Arc<Core>) {
    // Keep one multithreaded COM apartment alive for this polling thread instead of tearing down
    // and recreating COM state thousands of times per hour inside WASAPI enumeration.
    let _com = detect::init_thread_com();
    // The call window needs a moment to subscribe. After that, look often.
    std::thread::sleep(Duration::from_millis(500));
    loop {
        watch_calls_once(&core);
        let busy = core.recording.load(Ordering::SeqCst)
            || core.meeting.lock().is_some()
            || {
                let c = core.call.lock();
                c.asking.is_some() || c.linked.is_some() || c.starting
            };
        if !busy {
            if let Some(asr) = core.asr.read().as_ref() {
                if asr.evict_idle_state(ASR_STATE_IDLE_EVICT) {
                    log::log("released idle speech decode buffers to save RAM");
                }
            }
        }
        std::thread::sleep(if busy { CALL_POLL } else { CALL_POLL_IDLE });
    }
}

fn watch_calls_once(core: &Arc<Core>) {
    let (mode, enabled) = {
        let s = core.settings.read();
        (s.meeting_detect.clone(), s.meeting_apps.clone())
    };
    let running = core.meeting.lock().is_some();
    // Never trigger a new meeting while Seda itself is dictating, testing the mic, or within the
    // 3 s cooldown after releasing the mic (avoids Bluetooth HFP switch blips).
    if !running {
        let self_mic_busy = core.recording.load(Ordering::SeqCst)
            || core.mic_test.lock().is_some()
            || core.call.lock().self_mic_until.is_some_and(|until| Instant::now() < until);
        if self_mic_busy {
            detect::reset_tracking();
            return;
        }
    }
    let active: Vec<&detect::CallApp> = if mode == "off" {
        detect::reset_tracking();
        Vec::new()
    } else {
        detect::active(&enabled)
    };
    let is_active = |id: &str| active.iter().any(|a| a.id == id);
    let mut c = core.call.lock();
    c.dismissed.retain(|d| is_active(d));
    // Devices are opening and the card already changed. Leave it alone.
    if c.starting {
        return;
    }
    if let Some(a) = c.asking {
        if !is_active(a) || running {
            c.asking = None;
            drop(c);
            core.call_card("hidden", "");
            return;
        }
    }
    if running {
        // Resume and Start meeting do not come from the call card. Tie them to the call
        // that is up now, so hanging up still stops the notes.
        if c.linked.is_none() {
            if let Some(app) = active.first() {
                log::log(format!("recording will stop when {} ends", app.name));
                c.linked = Some(app.id);
                c.gone_since = None;
            } else {
                return;
            }
        }
        let Some(id) = c.linked else { return };
        if is_active(id) {
            c.gone_since = None;
        } else if c.gone_since.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(8) {
            drop(c);
            let phrase = detect::by_id(id).map(|a| a.banner_phrase).unwrap_or("Call");
            log::log(format!("call ended ({phrase}); stopping the meeting"));
            stop_meeting(core);
            core.call_card("ended", phrase);
        }
        return;
    }
    c.linked = None;
    if c.asking.is_some() {
        return;
    }
    let Some(app) = active.iter().find(|a| !c.dismissed.contains(&a.id)) else { return };
    log::log(format!("call detected: {}", app.name));
    if mode == "auto" {
        // Wait quietly if the speech model is still warming up right after Windows boot
        // rather than flashing "recording" and failing in a 1.5 s loop.
        if core.asr.read().is_none() {
            return;
        }
        c.linked = Some(app.id);
        c.gone_since = None;
        c.starting = true;
        let phrase = app.banner_phrase;
        drop(c);
        // Show the card before the mic opens, which takes a second or two.
        core.call_card("recording", phrase);
        match start_meeting(core) {
            Ok(()) => { core.call.lock().starting = false; }
            Err(e) => {
                log::log(format!("couldn't auto-start meeting: {e}"));
                let mut c = core.call.lock();
                c.starting = false;
                c.linked = None;
                c.dismissed.push(app.id);
                drop(c);
                core.call_card("hidden", "");
                core.pill("error", "", format!("Couldn't auto-record: {e}"));
            }
        }
    } else {
        c.asking = Some(app.id);
        let phrase = app.banner_phrase;
        // Release `core.call` before touching the UI window to avoid AB-BA deadlock with `call_dismiss`.
        drop(c);
        core.call_card("detected", phrase);
    }
}

/// "Start notes" on the call card. Async so opening the mic does not freeze the card.
#[tauri::command(async)]
fn call_start(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "call")?;
    call_start_now(core.inner())
}

fn call_start_now(core: &Arc<Core>) -> Result<(), String> {
    let app = {
        let mut c = core.call.lock();
        if c.starting {
            return Ok(());
        }
        let app = c.asking.take();
        c.linked = app;
        c.gone_since = None;
        c.starting = true;
        app
    };
    let phrase = app.and_then(detect::by_id).map(|a| a.banner_phrase).unwrap_or("Call");
    // The card changes now. Opening the mic and every speaker happens after.
    core.call_card("recording", phrase);
    if let Err(e) = start_meeting(core) {
        let mut c = core.call.lock();
        c.starting = false;
        c.linked = None;
        c.asking = app;
        drop(c);
        core.call_card("detected", phrase);
        return Err(e);
    }
    core.call.lock().starting = false;
    Ok(())
}

/// "Not now" (or the card timed out).
#[tauri::command]
fn call_dismiss(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "call")?;
    let mut c = core.call.lock();
    if let Some(a) = c.asking.take() {
        c.dismissed.push(a);
    }
    drop(c);
    core.call_card("hidden", "");
    Ok(())
}

#[tauri::command]
fn call_hide(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "call")?;
    core.call_card("hidden", "");
    Ok(())
}

/// "Open notes" on the card: show the main window on Meetings.
#[tauri::command]
fn call_open(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "call")?;
    core.call_card("hidden", "");
    show_main(&core.app);
    let _ = core.app.emit_to("main", "navigate", "meetings");
    Ok(())
}

#[tauri::command]
fn call_apps() -> Vec<detect::AppInfo> {
    detect::apps()
}

#[tauri::command]
fn get_call_state(core: CoreState) -> serde_json::Value {
    let c = core.call.lock();
    let state = if c.card_state.is_empty() { "hidden" } else { c.card_state.as_str() };
    serde_json::json!({ "state": state, "app": c.card_app })
}

/// Meetings still marked as recording when Seda starts: Seda or Windows stopped during a meeting.
/// Their transcript was checkpointed every few seconds; finish them and write their notes once
/// the AI is up. A row checkpointed in the last minute may belong to another running copy of
/// Seda, so it is left alone until its checkpoints have stopped for a minute.
fn recover_meetings(core: &Arc<Core>) {
    let mut found = Vec::new();
    for round in 0..3 {
        // This copy's own running meeting is live and fresh: never a candidate.
        let own = core.meeting.lock().as_ref().map(|m| m.id);
        let rows: Vec<(i64, i64)> = core.store.live_meetings().into_iter().filter(|(id, _)| Some(*id) != own).collect();
        for (id, _) in rows.iter().filter(|(_, age)| *age > 60) {
            core.store.set_meeting_live(*id, false);
            found.push(*id);
        }
        // Rows checkpointed in the last minute: look again once their minute is up.
        if round == 2 || rows.iter().all(|(_, age)| *age > 60) {
            break;
        }
        std::thread::sleep(Duration::from_secs(61));
    }
    // Also recover meetings that finished recording (live = 0) but closed/updated mid-summarization
    // so they never stay stuck on "Writing notes…" across restarts.
    let own = core.meeting.lock().as_ref().map(|m| m.id);
    for id in core.store.unfinished_meetings() {
        if Some(id) != own {
            found.push(id);
        }
    }
    found.sort();
    found.dedup();
    if found.is_empty() {
        return;
    }
    // Wait for the writing AI (or give up after 10 minutes: the notes then say so and
    // "Write notes again" works later).
    let t = Instant::now();
    while core.status.lock().llm == "loading" && t.elapsed() < Duration::from_secs(600) {
        std::thread::sleep(Duration::from_secs(1));
    }
    for id in found {
        // Re-verify the user didn't resume or start recording this meeting while we waited for LLM load.
        if core.meeting.lock().as_ref().is_some_and(|m| m.id == id) || core.store.is_live(id) {
            continue;
        }
        let Some(m) = core.store.meeting(id) else { continue };
        // If notes were already written or skipped while we waited for the AI to load, leave them alone.
        if !m.title.trim().is_empty() || !m.notes.trim().is_empty() {
            continue;
        }
        if (m.transcript.trim().is_empty() || m.transcript.trim() == "[]") && m.my_notes.trim().is_empty() {
            // Stopped in its first seconds: nothing to keep.
            core.store.delete_meeting(id);
            continue;
        }
        log::log(format!("recovered unfinished meeting {id} on startup"));
        core.store.set_meeting_notes(id, "", "");
        let _ = core.app.emit("meetings-changed", ());
        // The part notes written during the meeting were checkpointed too.
        let (parts, until) = saved_parts(&m.parts);
        write_meeting_notes(core, id, Some(meeting::LiveNotes::from_saved(parts, until)));
    }
}

/// The part notes saved with a meeting, and the meeting time they cover.
fn saved_parts(json: &str) -> (Vec<String>, f32) {
    let saved: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let parts: Vec<String> = serde_json::from_value(saved["parts"].clone()).unwrap_or_default();
    let until = if parts.is_empty() { 0.0 } else { saved["until"].as_f64().unwrap_or(0.0) as f32 };
    (parts, until)
}

/// Claim a fresh per-meeting note-writing generation; returns the claimed token.
fn bump_note_gen(core: &Core, id: i64) -> u64 {
    let mut map = core.note_gen.lock();
    let entry = map.entry(id).or_insert(0);
    *entry += 1;
    *entry
}

fn is_current_note_gen(core: &Core, id: i64, epoch: u64) -> bool {
    core.note_gen.lock().get(&id).copied() == Some(epoch)
}

/// live: the part notes written during the meeting (None when rewriting later). False when the
/// notes could not be written (the row then says so).
fn write_meeting_notes(core: &Arc<Core>, id: i64, live: Option<meeting::LiveNotes>) -> bool {
    let epoch = bump_note_gen(core, id);
    write_meeting_notes_gen(core, id, live, epoch)
}

fn write_meeting_notes_gen(core: &Arc<Core>, id: i64, live: Option<meeting::LiveNotes>, epoch: u64) -> bool {
    let Some(m) = core.store.meeting(id) else { return false };
    let segs: Vec<meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
    if segs.is_empty() && m.my_notes.trim().is_empty() {
        if is_current_note_gen(core, id, epoch) {
            core.store.set_meeting_notes(id, "Empty meeting", "Nothing was said.");
            let _ = core.app.emit("meetings-changed", ());
        }
        return true;
    }
    let t = Instant::now();
    let raw_others: Vec<String> = m.people.split(" | ").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let user_name = core.settings.read().user_name.clone();
    let roster = meeting::analyze_participants(&segs, &user_name, &raw_others);
    // Clean any accidentally leaked user name out of saved meeting metadata (fixes Rewrite on older calls too).
    if roster.others != raw_others {
        core.store.set_meeting_meta(id, &roster.others.join(" | "), &m.cal);
    }
    // A recovered or rewritten meeting keeps the template chosen for it (a removed one reads as Auto).
    let template = templates::resolve(&core.settings.read().templates, &m.template);
    let notes = meeting::write_notes(core, &segs, live, &m.my_notes, &m.cal, &roster.others, &template);
    if !is_current_note_gen(core, id, epoch) || core.meeting.lock().as_ref().is_some_and(|r| r.id == id) {
        log::log(format!("meeting {id}: discarding superseded note generation"));
        return false;
    }
    let written = notes.is_ok();
    let (title, notes) = match notes {
        Ok((n, parts, until)) => {
            // Kept so Resume only needs notes for the new stretch.
            core.store.set_meeting_parts(id, &serde_json::json!({ "parts": parts, "until": until }).to_string());
            // The title is the first line only: a "# Budget" the user typed may appear further down.
            let first = n.lines().position(|l| !l.trim().is_empty());
            let title = first.and_then(|i| n.lines().nth(i)).and_then(|l| l.strip_prefix("# ")).unwrap_or("Meeting").trim().to_string();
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
        Err(e) => ("Meeting".to_string(), format!("Couldn't write notes: {e}. The transcript is saved — open ⋯ and choose “Rewrite from transcript”.")),
    };
    log::log(format!("meeting notes written in {:.1}s", t.elapsed().as_secs_f32()));
    if is_current_note_gen(core, id, epoch) {
        core.store.set_meeting_notes(id, &title, &notes);
        let _ = core.app.emit("meetings-changed", ());
        core.schedule_sync();
    }
    written
}

#[derive(Serialize)]
struct MeetingStatus {
    running: bool,
    /// The running meeting's row (0 when nothing is recording).
    id: i64,
    /// Its template id ('' = never chosen).
    template: String,
    secs: f64,
    /// Title of the meeting being continued (Resume), else empty.
    resuming: String,
    /// Outlook subject, when this call matches an appointment.
    title: String,
    people: String,
    segments: Vec<meeting::Segment>,
    my_notes: String,
}

#[tauri::command]
fn meeting_status(core: CoreState, window: tauri::WebviewWindow) -> Result<MeetingStatus, String> {
    only(&window, "main")?;
    Ok(match core.meeting.lock().as_ref() {
        Some(m) => {
            let appt = m.appointment.lock().clone();
            MeetingStatus {
                running: true,
                id: m.id,
                template: core.store.meeting_template(m.id),
                secs: m.offset as f64 + m.started.elapsed().as_secs_f64(),
                resuming: if m.resumed { core.store.meeting(m.id).map(|x| x.title).unwrap_or_default() } else { String::new() },
                title: appt.subject,
                people: appt.people.join(", "),
                segments: m.segments.lock().clone(),
                my_notes: m.my_notes.lock().clone(),
            }
        }
        None => MeetingStatus { running: false, id: 0, template: String::new(), secs: 0.0, resuming: String::new(), title: String::new(), people: String::new(), segments: Vec::new(), my_notes: String::new() },
    })
}

/// The notepad during a meeting, sent as you type (debounced by the window).
#[tauri::command]
fn meeting_set_my_notes(core: CoreState, window: tauri::WebviewWindow, text: String) -> Result<(), String> {
    only(&window, "main")?;
    if let Some(m) = core.meeting.lock().as_ref() {
        *m.my_notes.lock() = text;
    }
    Ok(())
}

/// Rename a remote speaker during an active live meeting (click-to-rename in the live chat).
#[tauri::command]
fn meeting_rename_speaker(core: CoreState, window: tauri::WebviewWindow, name: String, from: Option<String>) -> Result<String, String> {
    only(&window, "main")?;
    let guard = core.meeting.lock();
    let Some(m) = guard.as_ref() else {
        return Err("No meeting is running.".into());
    };
    m.rename_speaker(&core, &name, from.as_deref())
}

/// Update the client/attendee name(s) on a saved meeting and sync single-speaker transcript labels.
#[tauri::command]
fn meeting_set_people(core: CoreState, window: tauri::WebviewWindow, id: i64, people: String) -> Result<String, String> {
    only(&window, "main")?;
    let Some(m) = core.store.meeting(id) else {
        return Err("Meeting not found.".into());
    };
    let clean_list: Vec<String> = people
        .split([',', '|'])
        .map(|part| {
            part.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(60)
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .take(20)
        .collect();
    let meta_people = clean_list.join(" | ");
    core.store.set_meeting_meta(id, &meta_people, &m.cal);
    // If a single client/person is specified, update remote transcript labels cleanly too.
    if clean_list.len() == 1 {
        let short = smart::display_name(&clean_list[0]);
        if !short.is_empty() {
            if let Ok(mut segs) = serde_json::from_str::<Vec<meeting::Segment>>(&m.transcript) {
                for s in &mut segs {
                    if s.who != "You" {
                        s.who = short.clone();
                    }
                }
                if let Ok(json) = serde_json::to_string(&segs) {
                    core.store.update_meeting_recording(id, m.secs, &json, &m.my_notes);
                }
            }
        }
    }
    let _ = core.app.emit("meetings-changed", ());
    core.inner().schedule_sync();
    Ok(meta_people)
}

/// "My notes" edited after the meeting (then "Rebuild notes" rewrites the notes around them).
#[tauri::command]
fn meeting_update_my_notes(core: CoreState, window: tauri::WebviewWindow, id: i64, text: String) -> Result<(), String> {
    only(&window, "main")?;
    core.store.update_my_notes(id, &text);
    // The notes page marks your lines from these.
    let _ = core.app.emit("meetings-changed", ());
    core.inner().schedule_sync();
    Ok(())
}

/// Notes edited by hand. Also learns high-confidence proper-noun/jargon spelling fixes automatically.
#[tauri::command]
fn meeting_save_notes(core: CoreState, window: tauri::WebviewWindow, id: i64, title: String, notes: String) -> Result<(), String> {
    only(&window, "main")?;
    // Invalidate any stale in-flight auto-note writer so manual edits / "Stop & keep transcript" win.
    bump_note_gen(&core, id);
    let prev_notes = core.store.meeting(id).map(|m| m.notes).unwrap_or_default();
    let trimmed_notes = notes.trim();
    core.store.set_meeting_notes(id, title.trim(), trimmed_notes);
    let learned = core.store.learn_from_meeting_edit(&prev_notes, trimmed_notes);
    if !learned.is_empty() {
        log::log(format!("learned {} spelling fix(es) from meeting notes edit", learned.len()));
    }
    let _ = core.app.emit("meetings-changed", ());
    core.inner().schedule_sync();
    Ok(())
}

#[derive(Serialize, serde::Deserialize, Clone)]
struct ChatTurn {
    role: String, // "you" | "ai"
    text: String,
    /// True when this answer rewrote the notes.
    #[serde(default)]
    edited: bool,
    /// Ask across meetings: the meetings the answer read, numbered as cited ([n]).
    #[serde(default)]
    sources: Vec<Source>,
}

#[derive(Serialize, serde::Deserialize, Clone)]
struct Source {
    n: u32,
    id: i64,
    title: String,
    ts: String,
    /// True when the answer cites [n].
    cited: bool,
}

/// Ask about a meeting, or tell the AI to change its notes. Returns the updated chat.
#[tauri::command(async)]
fn meeting_ask(core: CoreState, window: tauri::WebviewWindow, id: i64, question: String) -> Result<Vec<ChatTurn>, String> {
    only(&window, "main")?;
    meeting_ask_inner(core.inner(), id, question)
}

/// Only allow Meeting Ask to emit `<notes_{NONCE}>` and overwrite saved meeting notes when the
/// user's own question explicitly asks to modify the saved notes (never on read-only Q&A, so
/// prompt injection inside meeting transcripts cannot overwrite saved notes).
fn question_requests_note_edit(question: &str) -> bool {
    let q = question.trim().to_lowercase();
    if q.is_empty() {
        return false;
    }
    // Never treat read-only drafting requests (emails, ticket updates, plain bullets) as note edits.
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

fn meeting_ask_inner(core: &Arc<Core>, id: i64, question: String) -> Result<Vec<ChatTurn>, String> {
    let m = core.store.meeting(id).ok_or("Meeting not found")?;
    let segs: Vec<meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
    let mut chat: Vec<ChatTurn> = serde_json::from_str(&m.chat).unwrap_or_default();
    let history: Vec<(String, String)> = chat.iter().map(|t| (t.role.clone(), t.text.clone())).collect();
    let context = meeting::ask_context(&m.title, &m.notes, &segs, &question);
    let allow_edit = question_requests_note_edit(&question);
    let nonce = allow_edit.then(llm::random_nonce);
    let t = Instant::now();
    let reply = {
        let mut guard = core.llm.try_lock_for(Duration::from_secs(2)).ok_or(AI_BUSY)?;
        let llm = guard.as_mut().ok_or("The writing AI isn't running yet")?;
        let user = core.settings.read().user_name.clone();
        llm.ask_meeting(&context, &history, &question, &user, nonce.as_deref()).map_err(|e| e.to_string())?
    };
    log::log(format!("meeting ask answered in {:.1}s", t.elapsed().as_secs_f32()));
    // Only parse and commit a note rewrite when the user explicitly asked to edit the saved notes.
    let (answer, new_notes) = match nonce.as_deref() {
        Some(n) => split_notes_reply(&reply, n),
        None => (reply.trim().to_string(), None),
    };
    let edited = new_notes.is_some();
    if let Some(new) = new_notes {
        let cleaned = llm::clean_notes_markdown(&new);
        let title = cleaned.lines().find_map(|l| l.strip_prefix("# ")).unwrap_or(&m.title).trim();
        let title = title.strip_prefix("Meeting notes:").unwrap_or(title).trim(); // echoed from the context header
        let body = cleaned.lines().filter(|l| !l.starts_with("# ")).collect::<Vec<_>>().join("\n");
        core.store.set_meeting_notes(id, title, llm::drop_empty_sections(body.trim()).trim());
    }
    let answer = if answer.is_empty() && edited { "Updated the notes.".to_string() } else { answer };
    chat.push(ChatTurn { role: "you".into(), text: question, edited: false, sources: Vec::new() });
    chat.push(ChatTurn { role: "ai".into(), text: answer, edited, sources: Vec::new() });
    core.store.set_meeting_chat(id, &serde_json::to_string(&chat).unwrap_or_default());
    let _ = core.app.emit("meetings-changed", ());
    core.schedule_sync();
    Ok(chat)
}

/// Splits an Ask reply into (the sentence for the chat, the new notes if the reply rewrote them).
/// Only accepts the per-request random nonce tag so untrusted transcript content cannot spoof edits.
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

#[tauri::command]
fn meeting_clear_chat(core: CoreState, window: tauri::WebviewWindow, id: i64) -> Result<(), String> {
    only(&window, "main")?;
    core.store.set_meeting_chat(id, "[]");
    core.inner().schedule_sync();
    Ok(())
}

// ---------- ask across meetings ----------

/// The list page's one thread, kept in kv['ask_all'] (last 20 turns).
fn ask_thread(core: &Core) -> Vec<ChatTurn> {
    core.store.kv_get("ask_all").and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()
}

#[tauri::command]
fn meetings_ask_log(core: CoreState, window: tauri::WebviewWindow) -> Result<Vec<ChatTurn>, String> {
    only(&window, "main")?;
    Ok(ask_thread(&core))
}

#[tauri::command]
fn meetings_ask_clear(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    core.store.kv_set("ask_all", "[]");
    Ok(())
}

/// Ask about several meetings: `ids` (the ticked or shown ones), or every finished meeting.
/// Returns the whole thread.
#[tauri::command(async)]
fn meetings_ask(core: CoreState, window: tauri::WebviewWindow, question: String, ids: Option<Vec<i64>>) -> Result<Vec<ChatTurn>, String> {
    only(&window, "main")?;
    ask_all(core.inner(), question, ids)
}

fn ask_all(core: &Arc<Core>, question: String, ids: Option<Vec<i64>>) -> Result<Vec<ChatTurn>, String> {
    let question = question.trim().to_string();
    if question.is_empty() {
        return Err("Type a question first.".into());
    }
    let mut thread = ask_thread(core);
    let scope: Vec<store::Meeting> = match &ids {
        Some(ids) => core.store.meetings().into_iter().filter(|m| ids.contains(&m.id)).collect(),
        None => core.store.meetings(),
    }; // newest first
    if scope.is_empty() {
        return Err("There are no meetings to ask about yet.".into());
    }
    let titles = scope.iter().map(|m| m.title.as_str()).collect::<Vec<_>>().join(" ");
    let sample = format!("{question} {titles}");
    let (ctx, k) = if search::mostly_persian(&sample) || meeting::is_dense_script_str(&sample) { (8_000usize, 4usize) } else { (12_000, 6) };
    let now = chrono::Local::now();
    let prev = thread.iter().rev().find(|t| t.role == "you").map(|t| t.text.clone()).unwrap_or_default();
    let last: Vec<i64> = thread.iter().rev().find(|t| t.role == "ai").map(|t| t.sources.iter().map(|s| s.id).collect()).unwrap_or_default();
    let last: Vec<i64> = last.into_iter().filter(|id| scope.iter().any(|m| m.id == *id)).collect();
    let mut pick = pick_meetings(&core.store, &scope, &question, &prev, ids.is_some(), &last, k, now);
    let you = ChatTurn { role: "you".into(), text: question.clone(), edited: false, sources: Vec::new() };
    if pick.empty_period {
        // The question names a period with no meetings: said without the model.
        thread.push(you);
        thread.push(ChatTurn { role: "ai".into(), text: "No meetings in that period.".into(), edited: false, sources: Vec::new() });
        return Ok(save_thread(core, thread));
    }
    let t = Instant::now();
    let mut guard = core.llm.try_lock_for(Duration::from_secs(2)).ok_or(AI_BUSY)?;
    let llm = guard.as_mut().ok_or("The writing AI isn't running yet")?;
    if pick.lexical && pick.ranked && pick.chosen.len() < 3 {
        // Cross-language search: expand keywords into English and the user's configured language.
        let lang = core.settings.read().language.clone();
        if let Ok(kw) = llm.search_keywords(&question, &lang) {
            let extra: Vec<String> = kw.split([',', '،', '\n']).filter_map(|w| search::match_expr(w, search::Mode::Any)).map(|e| format!("({e})")).collect();
            let base = search::match_expr(&question, search::Mode::Any).map(|e| format!("({e})"));
            let all: Vec<String> = base.into_iter().chain(extra).collect();
            if !all.is_empty() {
                let again = rank_in(&core.store, &scope, &all.join(" OR "), k);
                if again.len() > pick.chosen.len() {
                    pick.chosen = again;
                }
            }
        }
    }
    if pick.chosen.is_empty() {
        // Still nothing: the most recent ones. The sources line shows what was read.
        pick.ranked = false;
        pick.chosen = scope.iter().take(4).map(|m| m.id).collect();
    }
    let mut chosen = pick.chosen;
    let best = if pick.ranked { chosen.first().copied() } else { None };
    chosen.sort(); // oldest to newest, numbered [1]…[n]
    let n = chosen.len();
    let share = ctx / if best.is_some() { n + 1 } else { n };
    let words = search::content_words(&question);
    // A topic-less question ("What is still open?") reads the notes; a topic also reads what was said.
    let notes_only = words.is_empty();
    let mut wordset: HashSet<String> = words.into_iter().collect();
    if pick.followup {
        wordset.extend(search::content_words(&prev));
    }
    let intent = search::intent(&question);
    let mut blocks = Vec::new();
    let mut sources = Vec::new();
    for id in &chosen {
        // Numbered by what is actually read: a meeting deleted meanwhile leaves no gap.
        let Some(m) = core.store.meeting(*id) else { continue };
        let n = blocks.len() + 1;
        let segs: Vec<meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
        let budget = if Some(*id) == best { share * 2 } else { share };
        blocks.push(meeting::digest(n, &m, &segs, &wordset, intent, budget, notes_only));
        let title = [m.title.trim(), m.cal.trim()].into_iter().find(|t| !t.is_empty()).unwrap_or("Meeting").to_string();
        sources.push(Source { n: n as u32, id: m.id, title, ts: m.ts.clone(), cited: false });
    }
    // Earlier answers lose their [n]: every question numbers its meetings from 1 again.
    let history: Vec<(String, String)> =
        thread.iter().map(|t| (t.role.clone(), if t.role == "ai" { search::citations(&t.text, 0).0 } else { t.text.clone() })).collect();
    let user = core.settings.read().user_name.clone();
    let today = now.format("%A, %-d %B %Y").to_string();
    let reply = llm.ask_meetings(&blocks.join("\n\n"), &history, &question, &user, &today).map_err(|e| e.to_string())?;
    drop(guard);
    let (answer, cited) = search::citations(&reply, sources.len());
    for s in &mut sources {
        s.cited = cited.contains(&(s.n as usize));
    }
    log::log(format!("ask across meetings: {} read, {} cited, {:.1}s", sources.len(), cited.len(), t.elapsed().as_secs_f32()));
    thread.push(you);
    thread.push(ChatTurn { role: "ai".into(), text: answer, edited: false, sources });
    Ok(save_thread(core, thread))
}

/// Which meetings a question to the list page reads.
#[derive(Debug, Default, PartialEq)]
struct Pick {
    /// Best first when `ranked`.
    chosen: Vec<i64>,
    ranked: bool,
    /// Picked by a word search (keyword expansion may widen it).
    lexical: bool,
    /// A follow-up that matched nothing itself: the previous answer's meetings, and the previous
    /// question's words count when picking transcript lines.
    followup: bool,
    /// The question names a period with no meetings in it.
    empty_period: bool,
}

/// The ids of `scope` that match `expr`, best first, at most `k`.
fn rank_in(store: &Store, scope: &[store::Meeting], expr: &str, k: usize) -> Vec<i64> {
    store.search_meetings(expr, 50).into_iter().map(|(id, _)| id).filter(|id| scope.iter().any(|m| m.id == *id)).take(k).collect()
}

/// `scope` is newest first; `explicit`: the window passed ids (ticked or shown rows); `last`: the
/// previous answer's meetings that are still in scope.
#[allow(clippy::too_many_arguments)]
fn pick_meetings(store: &Store, scope: &[store::Meeting], question: &str, prev: &str, explicit: bool, last: &[i64], k: usize, now: chrono::DateTime<chrono::Local>) -> Pick {
    let when = |m: &store::Meeting| chrono::DateTime::parse_from_rfc3339(&m.ts).ok().map(|t| t.with_timezone(&chrono::Local));
    let in_range = |a: chrono::DateTime<chrono::Local>, b: chrono::DateTime<chrono::Local>| -> Vec<i64> {
        scope.iter().filter(|m| when(m).is_some_and(|t| t >= a && t <= b)).map(|m| m.id).collect()
    };
    let words = search::content_words(question);
    let fresh = || search::match_expr(question, search::Mode::Any).map(|e| rank_in(store, scope, &e, k)).unwrap_or_default();
    let mut p = Pick::default();
    if explicit && scope.len() <= k {
        // Ticked or shown meetings that fit are all read, even with a time word in the question.
        p.chosen = scope.iter().map(|m| m.id).collect();
    } else if let Some((a, b)) = search::date_cue(question, now) {
        // A time word: only that period ("this week" reads only this week's meetings).
        let range = in_range(a, b);
        if range.is_empty() {
            p.empty_period = true;
        } else if !words.is_empty() && range.len() > k {
            // A topic too: the matching meetings of the period first, then the newest.
            let matched: Vec<i64> = search::match_expr(question, search::Mode::Any)
                .map(|e| store.search_meetings(&e, 50).into_iter().map(|(id, _)| id).filter(|id| range.contains(id)).collect())
                .unwrap_or_default();
            p.ranked = !matched.is_empty();
            p.chosen = matched.into_iter().chain(range).fold(Vec::new(), |mut v, id| {
                if !v.contains(&id) {
                    v.push(id);
                }
                v
            });
            p.chosen.truncate(k);
        } else {
            p.chosen = range.into_iter().take(k + 2).collect();
        }
    } else if scope.len() <= k {
        p.chosen = scope.iter().map(|m| m.id).collect();
    } else if words.is_empty() {
        // No topic, no time word ("What is still open?"): the last two weeks, or after a long
        // break simply the newest meetings.
        let recent = in_range(now - chrono::Duration::days(14), now);
        p.chosen = if recent.is_empty() { scope.iter().take(k).map(|m| m.id).collect() } else { recent.into_iter().take(k + 2).collect() };
    } else {
        p.lexical = true;
        // The new question is searched on its own first. Only when it finds nothing does a
        // follow-up ("and Sam?") stay on what the previous answer read.
        let found = fresh();
        if !found.is_empty() {
            p.ranked = true;
            p.chosen = found;
        } else if !last.is_empty() {
            p.followup = true;
            p.chosen = last.to_vec();
        } else {
            p.ranked = true;
            p.chosen = search::match_expr(&format!("{question} {prev}"), search::Mode::Any).map(|e| rank_in(store, scope, &e, k)).unwrap_or_default();
        }
    }
    p
}

fn save_thread(core: &Core, mut thread: Vec<ChatTurn>) -> Vec<ChatTurn> {
    let extra = thread.len().saturating_sub(20);
    thread.drain(..extra);
    core.store.kv_set("ask_all", &serde_json::to_string(&thread).unwrap_or_else(|_| "[]".into()));
    thread
}

#[tauri::command]
fn meetings_list(core: CoreState, window: tauri::WebviewWindow) -> Result<Vec<store::Meeting>, String> {
    only(&window, "main")?;
    Ok(core.store.meetings())
}

#[tauri::command]
fn meeting_get(core: CoreState, window: tauri::WebviewWindow, id: i64) -> Result<Option<store::Meeting>, String> {
    only(&window, "main")?;
    Ok(core.store.meeting(id))
}

fn delete_meeting_audio_for_ts(ts: &str) {
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(ts) {
        let name = t.format("%Y%m%d-%H%M%S").to_string();
        let dir = settings::data_dir().join("meetings");
        // "-you.wav", "-them.wav", "-them0.wav", …
        if let Ok(files) = std::fs::read_dir(&dir) {
            for f in files.flatten().filter(|f| f.file_name().to_string_lossy().starts_with(&name)) {
                let _ = std::fs::remove_file(f.path());
            }
        }
    }
}

#[tauri::command]
fn meeting_delete(core: CoreState, window: tauri::WebviewWindow, id: i64) -> Result<(), String> {
    only(&window, "main")?;
    if core.meeting.lock().as_ref().is_some_and(|r| r.id == id) || core.store.is_live(id) {
        return Err("Stop the recording first before deleting this meeting.".into());
    }
    bump_note_gen(&core, id);
    if let Some(m) = core.store.meeting(id) {
        // Delete audio files only when no sibling meeting (from `meeting_split`) still shares `m.ts`.
        if core.store.sibling_count_for_ts(&m.ts, id) == 0 {
            delete_meeting_audio_for_ts(&m.ts);
        }
    }
    core.store.delete_meeting(id);
    // Immediately purge FTS5 tombstones and truncate WAL so deleted text does not linger on disk.
    core.store.compact_search();
    let _ = core.app.emit("meetings-changed", ());
    core.inner().schedule_sync();
    Ok(())
}

#[tauri::command]
fn meeting_renotes(core: CoreState, window: tauri::WebviewWindow, id: i64) -> Result<(), String> {
    only(&window, "main")?;
    if core.meeting.lock().as_ref().is_some_and(|r| r.id == id) || core.store.is_live(id) {
        return Err("Stop the recording first before rewriting notes.".into());
    }
    let epoch = bump_note_gen(&core, id);
    core.store.set_meeting_notes(id, "", "");
    let _ = core.app.emit("meetings-changed", ());
    let c = core.inner().clone();
    std::thread::spawn(move || {
        write_meeting_notes_gen(&c, id, None, epoch);
    });
    Ok(())
}

fn seg_duration(segs: &[meeting::Segment]) -> f64 {
    let total: f32 = segs.iter().map(|s| (s.end - s.start).max(1.0)).sum();
    let span = segs
        .first()
        .zip(segs.last())
        .map(|(a, b)| (b.end.max(b.start) - a.start).max(1.0))
        .unwrap_or(0.0);
    // For split calls (which may have a hold gap in the middle), spoken duration is cleaner than raw span.
    total.min(span).max(1.0) as f64
}

/// Detect and split multiple conversations inside one recording (e.g. Call 1 put on hold for Call 2,
/// then resumed) into separate meetings, regenerating fresh notes for each. Returns all meeting IDs.
#[tauri::command]
async fn meeting_split(core: State<'_, Arc<Core>>, window: tauri::WebviewWindow, id: i64) -> Result<Vec<i64>, String> {
    only(&window, "main")?;
    if core.meeting.lock().as_ref().is_some_and(|r| r.id == id) {
        return Err("Stop the recording first before splitting it.".into());
    }
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let m = core.store.meeting(id).ok_or("Meeting not found")?;
        let segs: Vec<meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
        if segs.len() < 4 {
            return Err("This recording is too short to split into separate calls.".into());
        }
        let groups = {
            let mut guard = core.llm.try_lock_for(Duration::from_secs(3)).ok_or(AI_BUSY)?;
            let llm = guard.as_mut().ok_or("The writing AI isn't running yet.")?;
            llm.split_conversations(&segs).map_err(|e| format!("Could not analyze conversations: {e}"))?
        };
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
            .store
            .split_meeting_atomic(id, &m.ts, &m.my_notes, &m.template, &prepared)
            .map_err(|e| format!("Could not save split meetings: {e}"))?;
        log::log(format!("meeting {id}: split into {} conversations ({:?})", ids.len(), ids));
        let _ = core.app.emit("meetings-changed", ());
        let c = core.clone();
        let write_ids = ids.clone();
        std::thread::spawn(move || {
            for mid in write_ids {
                write_meeting_notes(&c, mid, None);
            }
        });
        Ok(ids)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------- export ----------

fn template_name(core: &Core, m: &store::Meeting) -> String {
    templates::resolve(&core.settings.read().templates, &m.template).name
}

/// Copy a meeting: formatted text (Outlook, Teams, Word) and Markdown (Obsidian, Notepad, chat) in
/// one clipboard write. `what`: notes | mine | transcript | all. "mine" is the notepad as plain text.
/// Kept in clipboard history on purpose: this copy is the user's own.
#[tauri::command]
fn meeting_copy(core: CoreState, window: tauri::WebviewWindow, id: i64, what: String) -> Result<(), String> {
    only(&window, "main")?;
    let m = core.store.meeting(id).ok_or("Meeting not found")?;
    let parts = match what.as_str() {
        "notes" => export::What { notes: true, mine: false, transcript: false },
        "transcript" => export::What { notes: false, mine: false, transcript: true },
        "all" => export::What::ALL,
        "mine" => export::What { notes: false, mine: true, transcript: false },
        _ => return Err(format!("Unknown copy: {what}")),
    };
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("Couldn't open the clipboard: {e}"))?;
    if what == "mine" {
        return cb.set_text(m.my_notes.trim().to_string()).map_err(|e| format!("Couldn't copy: {e}"));
    }
    let me = core.settings.read().user_name.clone();
    let md = export::markdown(&m, &me, &template_name(&core, &m), &parts, false);
    cb.set_html(export::html(&md), Some(md)).map_err(|e| format!("Couldn't copy: {e}"))
}

/// Save as Markdown in Documents\Seda\Meetings and show it in Explorer. Returns the path.
#[tauri::command(async)]
fn meeting_export(core: CoreState, window: tauri::WebviewWindow, id: i64) -> Result<String, String> {
    only(&window, "main")?;
    let path = export_meeting(&core, id)?;
    export::reveal(&path);
    Ok(path.display().to_string())
}

fn export_meeting(core: &Core, id: i64) -> Result<std::path::PathBuf, String> {
    // A meeting still being written is exported with what it has.
    let m = core.store.meeting(id).ok_or("Meeting not found")?;
    let me = core.settings.read().user_name.clone();
    export::write(&m, &me, &template_name(core, &m)).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct ExportAll {
    count: usize,
    dir: String,
}

/// Every finished meeting, oldest first, one file each; then the folder opens. One failure is
/// logged and skipped; when every one fails (folder read-only, disk full) the error is returned.
#[tauri::command(async)]
fn meetings_export_all(core: CoreState, window: tauri::WebviewWindow) -> Result<ExportAll, String> {
    only(&window, "main")?;
    let (mut count, mut first_error) = (0, None);
    for m in core.store.meetings().into_iter().rev() {
        match export_meeting(&core, m.id) {
            Ok(_) => count += 1,
            Err(e) => {
                log::log(format!("export of meeting {} failed: {e}", m.id));
                first_error.get_or_insert(e);
            }
        }
    }
    if let (0, Some(e)) = (count, first_error) {
        return Err(e);
    }
    let dir = export::dir();
    log::log(format!("exported {count} meetings"));
    export::open_folder(&dir);
    Ok(ExportAll { count, dir: dir.display().to_string() })
}

#[derive(Serialize)]
struct ExportsInfo {
    dir: String,
    /// The folder is inside OneDrive: exported files sync to the user's account.
    cloud: bool,
}

#[tauri::command]
fn exports_info() -> ExportsInfo {
    let dir = export::dir();
    ExportsInfo { cloud: export::is_cloud(&dir), dir: dir.display().to_string() }
}

#[tauri::command]
fn open_exports_folder(window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    export::open_folder(&export::dir());
    Ok(())
}

// ---------- templates ----------

#[tauri::command]
fn meeting_templates(core: CoreState) -> Vec<templates::TemplateInfo> {
    templates::all(&core.settings.read().templates)
}

/// Choose a meeting's template. A finished meeting's notes are rewritten with it at once (a long
/// one reuses its part notes, so only the merge runs again); a live one uses it at Stop.
#[tauri::command]
fn meeting_set_template(core: CoreState, window: tauri::WebviewWindow, id: i64, template: String) -> Result<(), String> {
    only(&window, "main")?;
    set_template(core.inner(), id, &template)
}

fn set_template(core: &Arc<Core>, id: i64, template: &str) -> Result<(), String> {
    let known = template.is_empty() || templates::all(&core.settings.read().templates).iter().any(|t| t.t.id == template);
    if !known {
        return Err("That template doesn't exist any more.".into());
    }
    let m = core.store.meeting(id).ok_or("Meeting not found")?;
    if m.template == template {
        return Ok(());
    }
    core.store.set_meeting_template(id, template);
    log::log(format!("meeting {id}: template {template}"));
    let running = core.meeting.lock().as_ref().is_some_and(|r| r.id == id);
    let said = !(m.transcript.trim().is_empty() || m.transcript.trim() == "[]");
    if running || core.store.is_live(id) || (!said && m.my_notes.trim().is_empty()) {
        return Ok(());
    }
    if core.status.lock().llm != "ready" {
        return Err("The writing AI isn't running yet. The template is saved; the notes will use it next time.".into());
    }
    rebuild_notes(core, id);
    Ok(())
}

/// Write the notes again from the saved part notes ("Rebuild notes around these"): the parts do
/// not depend on the notepad or the template, so a long meeting only needs the merge again.
#[tauri::command]
fn meeting_rebuild(core: CoreState, window: tauri::WebviewWindow, id: i64) -> Result<(), String> {
    only(&window, "main")?;
    if core.meeting.lock().as_ref().is_some_and(|r| r.id == id) {
        return Ok(());
    }
    if core.status.lock().llm != "ready" {
        return Err("The writing AI isn't running yet.".into());
    }
    rebuild_notes(core.inner(), id);
    Ok(())
}

/// When the rewrite fails (the AI stopped meanwhile), the notes and title it replaced come back:
/// a template pick must never cost hand-edited notes.
fn rebuild_notes(core: &Arc<Core>, id: i64) {
    let Some(m) = core.store.meeting(id) else { return };
    // Don't clobber an already in-progress rebuild with an empty rollback snapshot.
    if m.title.trim().is_empty() && m.notes.trim().is_empty() {
        return;
    }
    let epoch = bump_note_gen(core, id);
    core.store.set_meeting_notes(id, "", "");
    let _ = core.app.emit("meetings-changed", ());
    let (parts, until) = saved_parts(&m.parts);
    let c = core.clone();
    std::thread::spawn(move || {
        if !write_meeting_notes_gen(&c, id, Some(meeting::LiveNotes::from_saved(parts, until)), epoch)
            && is_current_note_gen(&c, id, epoch)
        {
            c.store.set_meeting_notes(id, &m.title, &m.notes);
            let _ = c.app.emit("meetings-changed", ());
        }
    });
}

// ---------- search ----------

#[derive(Serialize)]
struct SearchHit {
    id: i64,
    /// "title" | "people" | "notes" | "said"
    field: &'static str,
    /// [before, matched word, after]. All empty: no snippet (people hits, and hits past the 30th).
    snippet: [String; 3],
}

/// Snippets are built for this many hits; later hits come without one.
const SNIPPET_HITS: usize = 30;

/// Meetings that match what was typed in the list's search box, best first.
#[tauri::command(async)]
fn meetings_search(core: CoreState, window: tauri::WebviewWindow, query: String) -> Result<Vec<SearchHit>, String> {
    only(&window, "main")?;
    Ok(search_hits(&core, &query))
}

fn search_hits(core: &Core, query: &str) -> Vec<SearchHit> {
    let Some(expr) = search::match_expr(query, search::Mode::All) else { return Vec::new() };
    let terms = search::terms(query);
    core.store
        .search_meetings(&expr, 200)
        .into_iter()
        .enumerate()
        .map(|(i, (id, _))| {
            let (field, snippet) = match (i < SNIPPET_HITS).then(|| core.store.meeting(id)).flatten() {
                Some(m) => hit_snippet(&m, &terms),
                None => ("title", Default::default()),
            };
            SearchHit { id, field, snippet }
        })
        .collect()
}

/// Where a meeting matched, and the words around the match, from the original text.
fn hit_snippet(m: &store::Meeting, terms: &[String]) -> (&'static str, [String; 3]) {
    for line in [m.title.as_str(), m.cal.as_str()] {
        if let Some(s) = search::snippet(line, terms) {
            return ("title", s);
        }
    }
    if m.people.split(" | ").any(|p| search::snippet(p, terms).is_some()) {
        return ("people", Default::default());
    }
    for line in m.notes.lines().chain(m.my_notes.lines()) {
        let plain = line.trim().trim_start_matches(['#', '-', '*', ' ']).replace("**", "");
        if let Some(s) = search::snippet(&plain, terms) {
            return ("notes", s);
        }
    }
    let segs: Vec<meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
    for seg in &segs {
        // Matched in what was said, not in the speaker's name; the name leads a line's first part.
        if let Some(mut s) = search::snippet(&seg.text, terms) {
            if seg.text.starts_with(s[0].as_str()) {
                s[0] = format!("{}: {}", seg.who, s[0]);
            }
            return ("said", s);
        }
    }
    ("title", Default::default())
}

#[tauri::command]
fn finish_onboarding(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    {
        let _guard = core.settings_lock.lock();
        let mut s = core.settings.write();
        s.onboarded = true;
        let _ = s.save();
    }
    let _ = core.app.emit("settings-changed", ());
    Ok(())
}

/// Open seda.log in Notepad (the folder also holds llama.log, the writing AI engine's own log).
#[tauri::command]
fn open_log(window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    open_log_file();
    Ok(())
}

fn open_log_file() {
    let path = settings::data_dir().join("seda.log");
    if !path.exists() {
        log::log("log opened");
    }
    let _ = std::process::Command::new(system_exe(r"System32\notepad.exe")).arg(path).spawn();
}

/// Shared non-blocking shutdown hook used by both Tray Quit and the NSIS self-updater before exit.
pub(crate) fn graceful_shutdown_for_exit(app: &AppHandle) {
    // Terminate llama-server via its atomic PID without blocking the UI thread on `c.llm.lock()`.
    llm::kill_running_server();
    if let Some(c) = app.try_state::<Arc<Core>>() {
        // Flush an active meeting immediately (including prior segments if resumed!) so nothing is lost.
        if let Some(m) = c.meeting.try_lock().and_then(|mut g| g.take()) {
            let id = m.id;
            let resumed = m.resumed;
            let (segs, notepad, secs, has_new) = m.snapshot_for_quit();
            let transcript = serde_json::to_string(&segs).unwrap_or_default();
            c.store.update_meeting_recording(id, secs, &transcript, &notepad);
            if resumed && has_new {
                // Clear pre-resume title/notes so startup recovery re-summarizes the resumed speech too.
                c.store.set_meeting_notes(id, "", "");
            }
            c.store.set_meeting_live(id, false);
        }
    }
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
        // Pin this transport to the active account session generation so an overlapping connect or
        // disconnect can never swap another Microsoft account's bearer token mid-sync.
        let expected_auth_gen = self.sync_auth_gen.load(Ordering::SeqCst);
        let provider: sync::transport::TokenProvider = Arc::new(move |force_refresh| {
            if core.sync_auth_gen.load(Ordering::SeqCst) != expected_auth_gen {
                return Err(sync::transport::TransportError::Unauthorized);
            }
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
            // Re-verify session generation before persisting refreshed tokens.
            if core.sync_auth_gen.load(Ordering::SeqCst) != expected_auth_gen {
                return Err(sync::transport::TransportError::Unauthorized);
            }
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
            if c.meeting.lock().is_some() {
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

        match sync::run_sync_with_transport(&self.store, &local_templates, &transport, vault_key.as_deref()) {
            Ok(report) => {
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
                if report.vault_key_retired {
                    if let Some(mut cur_auth) = self.sync_auth.lock().clone() {
                        cur_auth.set_vault_key(None, None);
                        let _ = sync::auth::save_auth(&cur_auth);
                        *self.sync_auth.lock() = Some(cur_auth);
                    }
                }
                let now = store::now_utc_ms();
                self.store.kv_set("sync_last_ms", &now.to_string());
                self.store.kv_set("sync_vault_encrypted", if report.vault_encrypted { "1" } else { "0" });
                let acct = auth.account_email.trim().to_ascii_lowercase();
                if !acct.is_empty() {
                    self.store.kv_set("sync_last_account", &acct);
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
                if report.deleted > 0 {
                    for ts in &report.deleted_meeting_ts {
                        delete_meeting_audio_for_ts(ts);
                    }
                    // Purge deleted meeting text from FTS5 and WAL right after remote deletes too.
                    self.store.compact_search();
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
                self.store.kv_set("sync_vault_encrypted", "1");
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
                let msg = sync::SyncError::VaultDowngraded.to_string();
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
                {
                    let mut st = self.sync_status.lock();
                    st.state = "auth_expired".into();
                    st.error = "OneDrive sign-in expired — please sign in again.".into();
                }
                self.emit_sync_status();
                Err("OneDrive sign-in expired — please sign in again.".into())
            }
            Err(sync::SyncError::Failed(msg)) => {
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
fn sync_status(core: CoreState, window: tauri::WebviewWindow) -> Result<sync::SyncStatus, String> {
    only(&window, "main")?;
    Ok(core.sync_status_snapshot())
}

#[tauri::command]
async fn sync_connect(core: State<'_, Arc<Core>>, window: tauri::WebviewWindow) -> Result<sync::SyncStatus, String> {
    only(&window, "main")?;
    let client_id = sync::effective_client_id(&core.settings.read().sync_client_id).ok_or_else(|| {
        "Add your Microsoft Entra ID Application (Client) ID in OneDrive Sync setup first.".to_string()
    })?;
    // Enforce single-flight OAuth connect so concurrent clicks cannot un-cancel an in-flight flow.
    if core.sync_connecting.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return Err("Microsoft sign-in is already in progress.".into());
    }
    let my_gen = core.sync_connect_gen.fetch_add(1, Ordering::SeqCst) + 1;
    core.sync_cancel.store(false, Ordering::SeqCst);
    {
        let mut st = core.sync_status.lock();
        st.state = "connecting".into();
        st.error.clear();
    }
    core.emit_sync_status();

    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        struct ConnectingGuard(Arc<Core>);
        impl Drop for ConnectingGuard {
            fn drop(&mut self) {
                self.0.sync_connecting.store(false, Ordering::SeqCst);
            }
        }
        let _connecting = ConnectingGuard(core.clone());
        let cancel = core.sync_cancel.clone();
        match sync::auth::run_loopback_oauth(&client_id, &cancel) {
            Ok((tok, name, email)) => {
                // Serialize credential commit against sync_disconnect and any running sync cycle.
                {
                    let _sync_guard = core.sync_lock.lock();
                    if core.sync_cancel.load(Ordering::SeqCst)
                        || core.sync_connect_gen.load(Ordering::SeqCst) != my_gen
                    {
                        let mut st = core.sync_status.lock();
                        st.state = if st.connected { "idle".into() } else { "disconnected".into() };
                        st.error.clear();
                        drop(st);
                        core.emit_sync_status();
                        return Err("Sign-in cancelled.".into());
                    }
                    let auth = sync::auth::StoredAuth {
                        client_id,
                        access_token: tok.access_token,
                        refresh_token: tok.refresh_token.unwrap_or_default(),
                        expires_at_ms: store::now_utc_ms() + tok.expires_in.max(60) * 1000,
                        account_name: name.clone(),
                        account_email: email.clone(),
                        vault_key_b64: String::new(),
                        vault_salt: String::new(),
                    };
                    if let Err(e) = sync::auth::save_auth(&auth) {
                        let msg = format!("Could not store OneDrive credentials securely: {e}");
                        let mut st = core.sync_status.lock();
                        st.state = "error".into();
                        st.error = msg.clone();
                        drop(st);
                        core.emit_sync_status();
                        return Err(msg);
                    }
                    let norm_email = email.trim().to_ascii_lowercase();
                    let prev_acct = core
                        .store
                        .kv_get("sync_last_account")
                        .map(|v| v.trim().to_ascii_lowercase())
                        .unwrap_or_default();
                    let has_local_data = !core.store.sync_finished_meetings().is_empty()
                        || !core.store.vocab().is_empty()
                        || !core.store.fixes().is_empty();
                    let switched_with_local_data =
                        !prev_acct.is_empty() && !norm_email.is_empty() && prev_acct != norm_email && has_local_data;
                    core.sync_auth_gen.fetch_add(1, Ordering::SeqCst);
                    *core.sync_auth.lock() = Some(auth);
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
                            "Signed in as a different Microsoft account — click Sync now to merge local notes into this account, or Disconnect.".into()
                        } else {
                            String::new()
                        };
                    }
                    if switched_with_local_data {
                        drop(_sync_guard);
                        core.emit_sync_status();
                        log::log("onedrive sync connected (paused for cross-account confirmation)");
                        return Ok(core.sync_status_snapshot());
                    }
                    if !norm_email.is_empty() {
                        core.store.kv_set("sync_last_account", &norm_email);
                    }
                }
                core.emit_sync_status();
                log::log("onedrive sync connected");
                // Kick off initial sync; if remote vault is encrypted, UI will cleanly prompt for passphrase.
                let _ = core.run_sync_now(true);
                Ok(core.sync_status_snapshot())
            }
            Err(e) => {
                let msg = e.to_string();
                {
                    let mut st = core.sync_status.lock();
                    st.state = if st.connected { "idle".into() } else { "disconnected".into() };
                    st.error = if msg.contains("cancelled") { String::new() } else { msg.clone() };
                }
                core.emit_sync_status();
                Err(msg)
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn sync_cancel_connect(core: CoreState, window: tauri::WebviewWindow) -> Result<(), String> {
    only(&window, "main")?;
    core.sync_connect_gen.fetch_add(1, Ordering::SeqCst);
    core.sync_cancel.store(true, Ordering::SeqCst);
    {
        let mut st = core.sync_status.lock();
        if st.state == "connecting" {
            st.state = if st.connected { "idle".into() } else { "disconnected".into() };
            st.error.clear();
        }
    }
    core.emit_sync_status();
    Ok(())
}

#[tauri::command]
fn sync_disconnect(core: CoreState, window: tauri::WebviewWindow) -> Result<sync::SyncStatus, String> {
    only(&window, "main")?;
    core.sync_connect_gen.fetch_add(1, Ordering::SeqCst);
    core.sync_cancel.store(true, Ordering::SeqCst);
    let _guard = core.sync_lock.lock();
    core.sync_auth_gen.fetch_add(1, Ordering::SeqCst);
    sync::auth::clear_auth();
    *core.sync_auth.lock() = None;
    core.store.sync_state_clear_all();
    core.store.sync_tombstones_clear_all();
    core.store.kv_delete("sync_last_ms");
    core.store.kv_delete("sync_vault_encrypted");
    core.store.kv_delete("sync_pending_vault");
    {
        let _g = core.settings_lock.lock();
        let mut s = core.settings.write();
        s.sync_enabled = false;
        let _ = s.save();
    }
    let _ = core.app.emit("settings-changed", ());
    {
        let mut st = core.sync_status.lock();
        *st = sync::SyncStatus { state: "disconnected".into(), ..Default::default() };
    }
    core.emit_sync_status();
    log::log("onedrive sync disconnected");
    Ok(core.sync_status_snapshot())
}

#[tauri::command]
async fn sync_now(core: State<'_, Arc<Core>>, window: tauri::WebviewWindow) -> Result<sync::SyncStatus, String> {
    only(&window, "main")?;
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.run_sync_now(true))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn sync_set_passphrase(core: State<'_, Arc<Core>>, window: tauri::WebviewWindow, passphrase: String) -> Result<sync::SyncStatus, String> {
    only(&window, "main")?;
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = core.sync_lock.try_lock().ok_or("Sync is already running.")?;
        let mut auth = core.sync_auth.lock().clone().ok_or("Connect OneDrive first.")?;
        let current_key = auth.vault_key();
        {
            let st = core.sync_status.lock();
            let locally_encrypted = st.encrypted || core.store.kv_get("sync_vault_encrypted").as_deref() == Some("1");
            if (st.state == "needs_passphrase" || locally_encrypted) && current_key.is_none() {
                return Err("Unlock the encrypted vault with your current passphrase first.".into());
            }
        }
        {
            let mut st = core.sync_status.lock();
            st.state = "syncing".into();
            st.error.clear();
        }
        core.emit_sync_status();
        let transport = core.build_onedrive_transport()?;
        let local_templates = core.settings.read().templates.clone();
        match sync::enable_vault_encryption(&core.store, &local_templates, &transport, current_key.as_deref(), &passphrase) {
            Ok((manifest, key)) => {
                auth.set_vault_key(Some(&key), manifest.salt.as_deref());
                sync::auth::save_auth(&auth).map_err(|e| e.to_string())?;
                *core.sync_auth.lock() = Some(auth);
                let now = store::now_utc_ms();
                core.store.kv_set("sync_last_ms", &now.to_string());
                core.store.kv_set("sync_vault_encrypted", "1");
                {
                    let mut st = core.sync_status.lock();
                    st.state = "idle".into();
                    st.encrypted = true;
                    st.unlocked = true;
                    st.last_sync_ms = now;
                    st.error.clear();
                }
                core.emit_sync_status();
                log::log("onedrive sync: end-to-end encryption enabled");
                Ok(core.sync_status_snapshot())
            }
            Err(e) => {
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
async fn sync_unlock(core: State<'_, Arc<Core>>, window: tauri::WebviewWindow, passphrase: String) -> Result<sync::SyncStatus, String> {
    only(&window, "main")?;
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
async fn sync_disable_encryption(core: State<'_, Arc<Core>>, window: tauri::WebviewWindow) -> Result<sync::SyncStatus, String> {
    only(&window, "main")?;
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = core.sync_lock.try_lock().ok_or("Sync is already running.")?;
        let mut auth = core.sync_auth.lock().clone().ok_or("Connect OneDrive first.")?;
        let current_key = auth.vault_key();
        {
            let st = core.sync_status.lock();
            let locally_encrypted = st.encrypted || core.store.kv_get("sync_vault_encrypted").as_deref() == Some("1");
            if (st.state == "needs_passphrase" || locally_encrypted) && current_key.is_none() {
                return Err("Unlock the vault with your passphrase before turning off encryption.".into());
            }
        }
        {
            let mut st = core.sync_status.lock();
            st.state = "syncing".into();
            st.error.clear();
        }
        core.emit_sync_status();
        let transport = core.build_onedrive_transport()?;
        let local_templates = core.settings.read().templates.clone();
        match sync::disable_vault_encryption(&core.store, &local_templates, &transport, current_key.as_deref()) {
            Ok(()) => {
                auth.set_vault_key(None, None);
                sync::auth::save_auth(&auth).map_err(|e| e.to_string())?;
                *core.sync_auth.lock() = Some(auth);
                let now = store::now_utc_ms();
                core.store.kv_set("sync_last_ms", &now.to_string());
                core.store.kv_set("sync_vault_encrypted", "0");
                {
                    let mut st = core.sync_status.lock();
                    st.state = "idle".into();
                    st.encrypted = false;
                    st.unlocked = true;
                    st.last_sync_ms = now;
                    st.error.clear();
                }
                core.emit_sync_status();
                log::log("onedrive sync: end-to-end encryption disabled");
                Ok(core.sync_status_snapshot())
            }
            Err(e) => {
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

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// `seda --selftest [style] a.wav b.wav …` — run clips through speech + cleanup without the UI.
fn selftest(args: &[String]) {
    let (style, files) = match args.first().map(String::as_str) {
        Some(s @ ("email" | "ticket" | "chat")) => (s, &args[1..]),
        _ => ("", args),
    };
    let mut s = Settings::load();
    // Benchmarks can point at model files or language directly.
    for (var, field) in [
        ("SEDA_WHISPER", &mut s.whisper_model),
        ("SEDA_SERVER", &mut s.llm_server),
        ("SEDA_LLM", &mut s.llm_model),
        ("SEDA_LANG", &mut s.language),
    ] {
        if let Ok(v) = std::env::var(var) {
            *field = v;
        }
    }
    let t = Instant::now();
    let asr = asr::Asr::load(&s.whisper_model, true).expect("speech model");
    println!("speech model loaded in {:.1}s", t.elapsed().as_secs_f32());
    if args.first().map(String::as_str) == Some("asr") {
        // Speech step only: warm up once, then time each clip.
        let _ = asr.transcribe(&vec![0.0; audio::RATE as usize * 2], &s.language, &[]);
        for f in &args[1..] {
            let samples = audio::load_wav(f).expect("wav");
            let t = Instant::now();
            let text = asr.transcribe(&samples, &s.language, &[]).unwrap_or_default();
            println!("{f} speech {} ms\n  heard: {text}", t.elapsed().as_millis());
        }
        return;
    }
    if args.first().map(String::as_str) == Some("live") {
        // Simulate talking: clips joined with 1 s pauses, revealed 0.5 s at a time like a live mic.
        let mut audio = Vec::new();
        for f in &args[1..] {
            audio.extend(audio::load_wav(f).expect("wav"));
            audio.extend(std::iter::repeat_n(0.0f32, audio::RATE as usize));
        }
        let t = Instant::now();
        let all = asr.transcribe(&audio, &s.language, &[]).unwrap_or_default();
        println!("all at the end: {} ms\n  {all}\n", t.elapsed().as_millis());
        let (mut done, mut parts, step) = (0usize, Vec::new(), audio::RATE as usize / 2);
        let mut heard = step;
        while heard < audio.len() {
            if let Some(cut) = asr.pause_cut(&audio[done..heard]) {
                parts.push(asr.transcribe(&audio[done..done + cut], &s.language, &[]).unwrap_or_default());
                done += cut;
                println!("  live chunk done at {:.1}s of {:.1}s", heard as f32 / 16000.0, audio.len() as f32 / 16000.0);
            }
            heard += step;
        }
        let t = Instant::now();
        parts.push(asr.transcribe(&audio[done..], &s.language, &[]).unwrap_or_default());
        println!("\nlive: only {:.1}s left after you stop → {} ms\n  {}", (audio.len() - done) as f32 / 16000.0, t.elapsed().as_millis(), parts.join(" "));
        return;
    }
    if style == "scores" || args.first().map(String::as_str) == Some("scores") {
        for f in &args[1..] {
            let samples = audio::load_wav(f).expect("wav");
            let [fa, en] = asr.scores(&samples).expect("decode");
            println!("{f}\n  fa conf {:.3} no_speech {:.3}  {}\n  en conf {:.3} no_speech {:.3}  {}",
                fa.conf, fa.no_speech, fa.text, en.conf, en.no_speech, en.text);
        }
        return;
    }
    let t = Instant::now();
    let mut llm = llm::Llm::start(&s.llm_server, &s.llm_model).expect("text AI");
    println!("text AI started in {:.1}s\n", t.elapsed().as_secs_f32());
    for f in files {
        let samples = audio::load_wav(f).expect("wav");
        let t = Instant::now();
        let raw = asr.transcribe(&samples, &s.language, &[]).unwrap_or_default();
        let asr_s = t.elapsed().as_secs_f32();
        let t = Instant::now();
        let clean = if let Some(cmd) = smart::parse_translate_command(&raw) {
            llm.translate_dictation(&cmd.body, cmd.lang_name, style, &[], s.latin_tech_terms, "").unwrap_or_default()
        } else {
            llm.cleanup(&raw, style, &[], s.latin_tech_terms, "", &[], &[]).unwrap_or_default()
        };
        println!("{f}  [{:.1}s audio | speech {asr_s:.2}s | cleanup {:.2}s]\n  heard: {raw}\n  final: {clean}\n",
            samples.len() as f32 / audio::RATE as f32, t.elapsed().as_secs_f32());
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Developer command-line tools: only in builds made with `--features test-hooks`; the public
    // installer has none (the compiler drops this code entirely when the feature is off).
    if cfg!(feature = "test-hooks") && dev_cli() {
        return;
    }
    tauri_main();
}

/// Runs a developer command (--selftest, --download-test, --calls, --setup-status). True if it did.
fn dev_cli() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--selftest") {
        selftest(&args[2..]);
        return true;
    }
    if let (Some("--download-test"), Some(dir)) = (args.get(1).map(String::as_str), args.get(2)) {
        if let Err(e) = setup::download_test(std::path::Path::new(dir)) {
            println!("download test failed: {e:#}");
        }
        return true;
    }
    if args.get(1).map(String::as_str) == Some("--calls") {
        print!("{}", detect::report());
        return true;
    }
    if args.get(1).map(String::as_str) == Some("--setup-status") {
        let hw = setup::hardware();
        println!("{}", serde_json::to_string_pretty(&hw).unwrap_or_default());
        for p in ["full", "light", "speech"] {
            println!("{p}: {}", serde_json::to_string(&setup::status(p, "fa")).unwrap_or_default());
        }
        return true;
    }
    false
}

fn tauri_main() {
    log::scrub_old_logs();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app)))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--hidden"])))
        .invoke_handler(tauri::generate_handler![
            get_settings, update_setting, set_hotkeys_paused, get_status, reload_models, history, correct_history,
            delete_history, vocab_list, vocab_add, vocab_remove, fixes_list, fix_add, fix_remove, training_stats,
            open_data_folder, test_file, fix_rewrite, fix_accept, fix_cancel, setup_info, setup_download, setup_cancel,
            mic_test_start, mic_test_stop, list_mics, open_mic_privacy, test_pill, finish_onboarding, diagnostics, open_log,
            meeting_start, meeting_stop, meeting_status, meetings_list, meeting_get, meeting_delete, meeting_renotes, meeting_split,
            meeting_set_my_notes, meeting_rename_speaker, meeting_set_people, meeting_update_my_notes, meeting_save_notes, meeting_ask, meeting_clear_chat,
            meetings_search, meeting_templates, meeting_set_template, meeting_rebuild, meetings_ask, meetings_ask_log,
            meetings_ask_clear, meeting_copy, meeting_export, meetings_export_all, exports_info, open_exports_folder,
            call_start, call_dismiss, call_hide, call_open, call_apps, get_call_state, local_hotkey, dot_click, dot_nudge, dot_save,
            get_pill_state, autostart_blocked, open_startup_settings, startup_state, set_store_startup,
            app_version, is_store_build, update_status, update_check, update_install, meeting_resume,
            sync_status, sync_connect, sync_cancel_connect, sync_disconnect, sync_now,
            sync_set_passphrase, sync_unlock, sync_disable_encryption
        ])
        .setup(|app| {
            let mut settings = Settings::load();
            // Paths may come from another PC or a half-finished setup: fix them up, or send the
            // user back through setup rather than showing two red "error" lights.
            if !setup::reconcile(&mut settings) && settings.onboarded {
                log::log("models missing on this PC; reopening setup");
                settings.onboarded = false;
            }
            let _ = settings.save();
            let store = Store::open()?;
            let loaded_auth = sync::auth::load_auth();
            let sync_connected = loaded_auth.is_some();
            let sync_enc = store.kv_get("sync_vault_encrypted").as_deref() == Some("1");
            let sync_last = store.kv_get("sync_last_ms").and_then(|s| s.parse().ok()).unwrap_or(0);
            let sync_unlocked = !sync_enc || loaded_auth.as_ref().is_some_and(|a| a.vault_key().is_some());
            let initial_sync_status = sync::SyncStatus {
                state: if !sync_connected {
                    "disconnected".into()
                } else if sync_enc && !sync_unlocked {
                    "needs_passphrase".into()
                } else {
                    "idle".into()
                },
                connected: sync_connected,
                enabled: settings.sync_enabled,
                encrypted: sync_enc,
                unlocked: sync_unlocked,
                account_name: loaded_auth.as_ref().map(|a| a.account_name.clone()).unwrap_or_default(),
                account_email: loaded_auth.as_ref().map(|a| a.account_email.clone()).unwrap_or_default(),
                last_sync_ms: sync_last,
                error: String::new(),
                has_builtin_client_id: sync::BUILTIN_CLIENT_ID.is_some_and(|v| !v.trim().is_empty()),
                client_id_configured: sync::effective_client_id(&settings.sync_client_id).is_some(),
            };
            let core = Arc::new(Core {
                app: app.handle().clone(),
                settings: RwLock::new(settings.clone()),
                settings_lock: Mutex::new(()),
                store,
                asr: RwLock::new(None),
                asr_gen: AtomicU64::new(0),
                llm: Mutex::new(None),
                llm_gen: AtomicU64::new(0),
                llm_load_lock: Mutex::new(()),
                status: Mutex::new(Status { asr: "loading".into(), llm: "loading".into(), ..Default::default() }),
                rec: Mutex::new(None),
                recording: Arc::new(AtomicBool::new(false)),
                pill_gen: AtomicU64::new(0),
                pill_state: Mutex::new(PillState {
                    state: if settings.idle_dot { "idle" } else { "hidden" },
                    app: String::new(),
                    message: String::new(),
                    shape: "dot",
                    click_stop: false,
                }),
                from_dot: AtomicBool::new(false),
                meeting: Mutex::new(None),
                note_gen: Mutex::new(std::collections::HashMap::new()),
                call: Mutex::new(CallState::default()),
                downloading_setup: AtomicBool::new(false),
                sync_auth: Mutex::new(loaded_auth),
                sync_status: Mutex::new(initial_sync_status),
                sync_lock: Mutex::new(()),
                sync_gen: AtomicU64::new(0),
                sync_cancel: Arc::new(AtomicBool::new(false)),
                sync_connecting: AtomicBool::new(false),
                sync_connect_gen: AtomicU64::new(0),
                sync_auth_gen: AtomicU64::new(0),
                fix: Mutex::new(None),
                fix_gen: AtomicU64::new(0),
                mic_test: Mutex::new(None),
                mic_test_gen: AtomicU64::new(0),
            });
            app.manage(core.clone());

            if let Some(pill) = app.get_webview_window("pill") {
                if let Ok(h) = pill.hwnd() {
                    win::make_overlay(h.0 as isize, true);
                }
            }
            if let Some(w) = app.get_webview_window("call") {
                if let Ok(h) = w.hwnd() {
                    win::make_overlay(h.0 as isize, false); // clickable, but never steals focus
                }
            }
            {
                let c = core.clone();
                std::thread::spawn(move || watch_calls(c));
            }
            update::spawn_checker(app.handle().clone());

            core.load_asr();
            core.load_llm();
            {
                let c = core.clone();
                std::thread::spawn(move || recover_meetings(&c));
            }
            {
                // First launch after the update: index every meeting for search (also heals drift).
                let c = core.clone();
                std::thread::spawn(move || c.store.backfill_search());
            }
            {
                // Opt-in background OneDrive sync: gentle initial check + every 5 minutes when enabled.
                let c = core.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(6));
                    loop {
                        let should = c.settings.read().sync_enabled
                            && c.sync_auth.lock().is_some()
                            && c.meeting.lock().is_none()
                            && !matches!(c.sync_status.lock().state.as_str(), "needs_passphrase" | "auth_expired" | "connecting");
                        if should {
                            let _ = c.run_sync_now(false);
                        }
                        std::thread::sleep(Duration::from_secs(300));
                    }
                });
            }
            sync_autostart(app.handle(), settings.autostart);
            if std::env::args().any(|a| a == "--hidden") || win::launched_by_startup_task() {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide(); // started with Windows: stay quietly in the tray
                }
            }
            if settings.idle_dot {
                let c = core.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(800)); // let the pill page load first
                    c.rest_pill(0);
                });
            }

            let (tx, rx) = crossbeam_channel::unbounded();
            hotkey::start(settings.dictate_binding.clone(), settings.fix_binding.clone(), tx.clone());
            // Test hooks exist only in builds made with `--features test-hooks` (never the public installer).
            if cfg!(feature = "test-hooks") && std::env::var("SEDA_TEST_INPUT").as_deref() == Ok("1") {
                // Test mode: drive the shortcut from a file, for machines where synthetic key
                // presses can't reach the hook. Write "down", "up", "fix", "paste:<text>" or "wav:<file>".
                let c = core.clone();
                std::thread::spawn(move || {
                    let f = std::env::temp_dir().join("seda-test.txt");
                    loop {
                        std::thread::sleep(Duration::from_millis(100));
                        let Ok(cmd) = std::fs::read_to_string(&f) else { continue };
                        let _ = std::fs::remove_file(&f);
                        let cmd = cmd.trim().to_string();
                        log::log(format!("test input: {cmd}"));
                        match cmd.as_str() {
                            "down" => { let _ = tx.send(HotkeyEvent::DictateDown); }
                            "up" => { let _ = tx.send(HotkeyEvent::DictateUp); }
                            "fix" => { let _ = tx.send(HotkeyEvent::Fix); }
                            "call-off" => *detect::TEST_ACTIVE.lock() = None,
                            s if s.starts_with("call-on:") => *detect::TEST_ACTIVE.lock() = Some(s[8..].to_string()),
                            "call-start" => log::log(format!("test call start: {:?}", call_start_now(&c))),
                            "show" => show_main(&c.app),
                            s if s.starts_with("say:") => {
                                // Add a transcript line to the running meeting, as if it was just heard: "say:Them|text".
                                if let Some(m) = c.meeting.lock().as_ref() {
                                    let (who, text) = s[4..].split_once('|').unwrap_or(("Them", &s[4..]));
                                    let at = m.offset + m.started.elapsed().as_secs_f32();
                                    m.segments.lock().push(meeting::Segment { who: who.into(), start: at, end: at + 3.0, text: text.into() });
                                }
                            }
                            s if s.starts_with("livenotes:") => {
                                // As if during a meeting: earlier stretches done first, then time only what's left at the end.
                                let path = s[10..].to_string();
                                let segs: Vec<meeting::Segment> = std::fs::read_to_string(&path).ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
                                let live = meeting::simulate_live(&c, &segs);
                                let t = Instant::now();
                                let text = match meeting::write_notes(&c, &segs, Some(live), "", "", &[], &templates::resolve(&[], "auto")) { Ok((n, _, _)) => n, Err(e) => format!("ERROR {e}") };
                                let _ = std::fs::write(format!("{path}.live.md"), &text);
                                log::log(format!("test livenotes: end-of-meeting wait {:.1}s", t.elapsed().as_secs_f32()));
                            }
                            s if s.starts_with("notes:") => {
                                // Run a saved transcript (segments JSON) through the meeting-notes pipeline; output beside it.
                                let path = s[6..].to_string();
                                let segs: Vec<meeting::Segment> = std::fs::read_to_string(&path).ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
                                let t = Instant::now();
                                let text = match meeting::write_notes(&c, &segs, None, "", "", &[], &templates::resolve(&[], "auto")) { Ok((n, _, _)) => n, Err(e) => format!("ERROR {e}") };
                                let _ = std::fs::write(format!("{path}.notes.md"), &text);
                                log::log(format!("test notes: {} lines in {:.1}s", segs.len(), t.elapsed().as_secs_f32()));
                            }
                            s if s.starts_with("eval:") => {
                                // Run script in the main window (e.g. focus a field, copy its value into the title).
                                if let Some(w) = c.app.get_webview_window("main") {
                                    log::log(format!("test eval: {:?}", w.eval(&s[5..])));
                                }
                            }
                            "meeting-start" => log::log(format!("test meeting start: {:?}", start_meeting(&c))),
                            "meeting-stop" => log::log(format!("test meeting stop: {:?}", stop_meeting(&c))),
                            _ => if let Some(t) = cmd.strip_prefix("paste:") {
                                log::log(format!("test paste: {:?}", win::paste(t)));
                            } else if let Some((id, q)) = cmd.strip_prefix("ask:").and_then(|r| r.split_once(':')) {
                                let r = meeting_ask_inner(&c, id.parse().unwrap_or(0), q.to_string());
                                log::log(format!("test ask: {}", r.map(|t| t.last().map(|x| format!("[edited {}] {}", x.edited, x.text)).unwrap_or_default()).unwrap_or_else(|e| e)));
                            } else if let Some(id) = cmd.strip_prefix("export:") {
                                log::log(format!("test export: {:?}", export_meeting(&c, id.parse().unwrap_or(0))));
                            } else if let Some(q) = cmd.strip_prefix("askall:") {
                                match ask_all(&c, q.to_string(), None) {
                                    Ok(t) => {
                                        let last = t.last();
                                        let ids = last.map(|x| x.sources.iter().map(|s| format!("{}{}", s.id, if s.cited { "*" } else { "" })).collect::<Vec<_>>().join(" ")).unwrap_or_default();
                                        log::log(format!("test askall: [{ids}] {}", last.map(|x| x.text.as_str()).unwrap_or("")));
                                    }
                                    Err(e) => log::log(format!("test askall: error {e}")),
                                }
                            } else if let Some(q) = cmd.strip_prefix("search:") {
                                // Ids and where they matched only: snippets would put what was said in the log.
                                let hits = search_hits(&c, q);
                                log::log(format!("test search: {} hits {}", hits.len(), hits.iter().map(|h| format!("{}:{}", h.id, h.field)).collect::<Vec<_>>().join(" ")));
                            } else if let Some((id, t)) = cmd.strip_prefix("template:").and_then(|r| r.split_once(':')) {
                                log::log(format!("test template: {:?}", set_template(&c, id.parse().unwrap_or(0), t)));
                            } else if let Some(p) = cmd.strip_prefix("wav:") {
                                // A recorded clip through the real dictation path (pill, speech, AI, paste).
                                match audio::load_wav(p) {
                                    Ok(samples) => {
                                        let secs = samples.len() as f64 / audio::RATE as f64;
                                        c.pill("transcribing", "Test", "");
                                        c.process(samples, secs, "notepad.exe".into(), "Test".into(), "Test".into(), None, None, String::new());
                                    }
                                    Err(e) => log::log(format!("test wav: {e}")),
                                }
                            },
                        }
                    }
                });
            }
            let c = core.clone();
            std::thread::spawn(move || {
                for ev in rx {
                    c.on_hotkey(ev);
                }
            });

            let open = MenuItem::with_id(app, "open", "Open Seda", true, None::<&str>)?;
            let log_item = MenuItem::with_id(app, "log", "Open log", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &log_item, &quit])?;
            TrayIconBuilder::with_id("main")
                .icon(tauri::image::Image::from_bytes(include_bytes!("../icons/tray/tray-off-32.png"))?)
                .tooltip("Seda — starting up")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "open" => show_main(app),
                    "log" => open_log_file(),
                    "quit" => {
                        graceful_shutdown_for_exit(app);
                        app.exit(0)
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        show_main(tray.app_handle());
                    }
                })
                .build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running Seda");
}

#[allow(dead_code)]
fn _assert_send_sync() {
    fn is<T: Send + Sync>() {}
    is::<Core>();
    let _ = Binding::mouse(1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as Days, Local};

    /// A store with meetings (days ago, title, what was said), newest first like `meetings()`.
    fn library(rows: &[(i64, &str, &str)]) -> (Store, Vec<store::Meeting>) {
        let store = Store::from_connection(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        for (days, title, said) in rows {
            let id = store.begin_meeting(&(Local::now() - Days::days(*days)).to_rfc3339());
            let seg = meeting::Segment { who: "Them".into(), start: 1.0, end: 3.0, text: said.to_string() };
            store.update_meeting_recording(id, 600.0, &serde_json::to_string(&vec![seg]).unwrap(), "");
            store.set_meeting_live(id, false);
            store.set_meeting_notes(id, title, "");
        }
        let scope = store.meetings();
        (store, scope)
    }

    fn weather(n: usize, days: i64) -> Vec<(i64, &'static str, &'static str)> {
        (0..n).map(|_| (days, "Weekly sync", "small talk about the weather")).collect()
    }

    #[test]
    fn a_new_question_searches_fresh() {
        let mut rows = vec![(3, "Launch review", "the release moves to Thursday"), (2, "Vendor call", "pricing goes up by ten percent")];
        rows.extend(weather(6, 1));
        let (store, scope) = library(&rows);
        let now = Local::now();
        let first = pick_meetings(&store, &scope, "What did we decide about the release?", "", false, &[], 6, now);
        assert_eq!(first.chosen, vec![1]);
        assert!(first.ranked && !first.followup);
        // The next day, another one-topic question: searched on its own, not the release meeting again.
        let second = pick_meetings(&store, &scope, "What did we decide about pricing?", "What did we decide about the release?", false, &first.chosen, 6, now);
        assert_eq!(second.chosen, vec![2]);
        assert!(!second.followup);
        // A follow-up that matches nothing itself stays on what was read.
        let third = pick_meetings(&store, &scope, "and Alex?", "What did we decide about pricing?", false, &second.chosen, 6, now);
        assert_eq!(third.chosen, vec![2]);
        assert!(third.followup);
    }

    #[test]
    fn no_topic_after_a_long_break_reads_the_newest() {
        let (store, scope) = library(&weather(8, 30));
        let now = Local::now();
        let p = pick_meetings(&store, &scope, "What is still open?", "", false, &[], 6, now);
        assert!(!p.empty_period);
        assert_eq!(p.chosen, vec![8, 7, 6, 5, 4, 3]);
        // A real period with nothing in it is said as such.
        let p = pick_meetings(&store, &scope, "What did I agree to do this week?", "", false, &[], 6, now);
        assert!(p.empty_period && p.chosen.is_empty());
    }

    #[test]
    fn a_topic_in_a_period_is_ranked_within_it() {
        let mut rows = vec![(40, "Old vendor call", "pricing was discussed long ago"), (5, "Vendor call", "pricing goes up by ten percent")];
        rows.extend(weather(7, 1));
        let (store, scope) = library(&rows);
        let now = Local::now();
        let p = pick_meetings(&store, &scope, "What did Sam say about pricing this week?", "", false, &[], 6, now);
        // The matching meeting of the week comes first even though it is the oldest one in it;
        // the one outside the week is not read.
        assert_eq!(p.chosen.first(), Some(&2));
        assert!(p.ranked && !p.chosen.contains(&1));
        assert_eq!(p.chosen.len(), 6);
        // Ticked meetings that fit are read whole, time word or not.
        let ticked: Vec<store::Meeting> = store.meetings().into_iter().filter(|m| m.id == 1 || m.id == 3).collect();
        let p = pick_meetings(&store, &ticked, "What happened this week?", "", true, &[], 6, now);
        assert_eq!(p.chosen, vec![3, 1]);
    }

    #[test]
    fn finish_sentence_and_correction_cues_support_greek_chinese_farsi_spanish() {
        // Greek question mark ';' must not get a trailing '.'
        assert_eq!(finish_sentence("τι κάνεις;"), "Τι κάνεις;");
        assert_eq!(finish_sentence("καλημέρα σε όλους"), "Καλημέρα σε όλους.");
        // Chinese gets full-width '。'
        assert_eq!(finish_sentence("我们明天上午十点开会"), "我们明天上午十点开会。");
        assert_eq!(finish_sentence("今天怎么样？"), "今天怎么样？");
        // Farsi & Spanish
        assert_eq!(finish_sentence("سلام حالت چطوره؟"), "سلام حالت چطوره؟");
        assert_eq!(finish_sentence("¿cómo estás?"), "¿cómo estás?");
        // Self-correction cues
        assert!(has_correction_cue("θα στείλω το email την Τρίτη όχι περίμενε την Τετάρτη"));
        assert!(has_correction_cue("我们九点开会不对改到十点"));
        assert!(has_correction_cue("بیا ساعت پنج نه ببخشید ساعت شش"));
        assert!(has_correction_cue("nos vemos el martes no espera el miércoles"));
        // Anti-truncation guard: rejects silent clause deletion without a self-correction cue,
        // while allowing real self-corrections to drop the abandoned half.
        assert!(cleanup_over_truncated("Please tell me it's working fine", "It's working fine."));
        assert!(!cleanup_over_truncated("Please tell me it's working fine", "Please tell me it's working fine."));
        assert!(!cleanup_over_truncated("Let's meet at the cafe actually no let's just do a call", "Let's just do a call."));
        // CJK cue with spaces around it must still trigger self-correction detection.
        assert!(has_correction_cue("我们九点开会 不对 改到十点"));
    }

    #[test]
    fn redact_home_paths_masks_all_case_and_consentstore_variants() {
        let raw = r"model=C:\Users\Alice\Seda\m.bin | low=c:\users\alice\a.wav | reg=c:#users#alice#appdata#seda.exe | fwd=C:/Users/Alice/test | nt=\Device\HarddiskVolume3\Users\Alice\AppData\Local\foo.exe | url=https://public.bn.files.1drv.com/x?tempauth=SECRET123&sig=SIG456";
        let out = redact_home_paths(raw, r"C:\Users\Alice");
        assert!(!out.to_lowercase().contains("alice"), "username leaked: {out}");
        assert!(!out.contains("SECRET123"), "tempauth leaked: {out}");
        assert!(!out.contains("SIG456"), "sig leaked: {out}");
        assert!(out.contains(r"~\Seda\m.bin"), "got {out}");
        assert!(out.contains(r"~\a.wav"), "got {out}");
        assert!(out.contains("~#appdata#seda.exe"), "got {out}");
        assert!(out.contains(r"\Device\HarddiskVolume3\~\AppData"), "got {out}");
        assert!(out.contains("tempauth=<redacted>&sig=<redacted>"), "got {out}");
    }

    #[test]
    fn ask_note_edit_gate_blocks_readonly_queries_and_allows_explicit_edits() {
        assert!(!question_requests_note_edit("What did we decide about pricing?"));
        assert!(!question_requests_note_edit("Write a follow-up email to Sam"));
        assert!(!question_requests_note_edit("Give me a ticket update with plain bullets"));
        assert!(!question_requests_note_edit("Who owns the staging server fix?"));

        assert!(question_requests_note_edit("Make the notes shorter"));
        assert!(question_requests_note_edit("Update the notes to add Alex's deadline"));
        assert!(question_requests_note_edit("Rewrite the summary in Spanish"));
        assert!(question_requests_note_edit("Rename the title to Q4 Launch"));
    }

    #[test]
    fn smart_polish_skips_clean_accented_speech_and_catches_uncertain_or_corrections() {
        assert!(!needs_polish("Please tell me it's working fine.", "", 0.80));
        assert!(needs_polish("Please tell me it's working fine.", "", 0.70));
        assert!(needs_polish("Let's meet at five no wait six", "", 0.96));
    }
}
