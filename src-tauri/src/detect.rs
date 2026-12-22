//! Call detection. Windows keeps a list of every app that has used the microphone, with
//! "started using" / "stopped using" times (the same data behind the mic icon in the taskbar).
//! An app whose stop time is 0 is using the mic right now. If that app is a call app, a call
//! has probably started.
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HWND, LPARAM, S_OK};
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, EDataFlow, IAudioSessionControl, IAudioSessionControl2,
    IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eRender,
};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_QWORD, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible};
use windows::core::{BOOL, Interface, PCWSTR, PWSTR};

pub struct CallApp {
    pub id: &'static str,
    pub name: &'static str,
    /// Short phrase used in the call banner ("<phrase> started", e.g. "Browser call", "Slack huddle").
    pub banner_phrase: &'static str,
    /// Executable names (lowercase) for classic desktop apps.
    exes: &'static [&'static str],
    /// Package family name prefixes for Store apps.
    packages: &'static [&'static str],
    /// Install locations (with %ENV% variables) used to tell whether it's installed.
    paths: &'static [&'static str],
    /// Counts as a call app until the user says otherwise.
    pub default_on: bool,
}

pub const APPS: &[CallApp] = &[
    CallApp { id: "teams", name: "Microsoft Teams", banner_phrase: "Microsoft Teams call", exes: &["ms-teams.exe", "teams.exe", "msteams.exe", "ms-teamsupdate.exe", "teamsclassic.exe"], packages: &["msteams_", "microsoftteams_", "microsoft.teams"], paths: &["%LOCALAPPDATA%\\Microsoft\\Teams", "%LOCALAPPDATA%\\Packages\\MSTeams_8wekyb3d8bbwe", "%LOCALAPPDATA%\\Packages\\MicrosoftTeams_8wekyb3d8bbwe"], default_on: true },
    CallApp { id: "zoom", name: "Zoom", banner_phrase: "Zoom meeting", exes: &["zoom.exe", "zoomworkplace.exe", "cpthost.exe"], packages: &[], paths: &["%APPDATA%\\Zoom\\bin\\Zoom.exe", "%PROGRAMFILES%\\Zoom\\bin\\Zoom.exe"], default_on: true },
    CallApp { id: "browser", name: "Browser calls (Meet, Zoom, Teams…)", banner_phrase: "Browser call", exes: &["chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "arc.exe", "vivaldi.exe", "zen.exe", "waterfox.exe", "librewolf.exe", "floorp.exe"], packages: &["thebrowsercompany.arc_", "mozilla.firefox_", "operasoftware.opera", "brave."], paths: &["%PROGRAMFILES%\\Google\\Chrome\\Application\\chrome.exe", "%PROGRAMFILES(X86)%\\Microsoft\\Edge\\Application\\msedge.exe", "%PROGRAMFILES%\\Mozilla Firefox\\firefox.exe", "%LOCALAPPDATA%\\BraveSoftware\\Brave-Browser\\Application\\brave.exe"], default_on: true },
    CallApp { id: "webex", name: "Webex", banner_phrase: "Webex meeting", exes: &["webex.exe", "ciscocollabhost.exe", "webexmta.exe", "atmgr.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\CiscoSparkLauncher", "%PROGRAMFILES%\\Cisco Spark"], default_on: true },
    CallApp { id: "slack", name: "Slack", banner_phrase: "Slack huddle", exes: &["slack.exe"], packages: &["91750d7e.slack_"], paths: &["%LOCALAPPDATA%\\slack"], default_on: true },
    CallApp { id: "gotomeeting", name: "GoTo Meeting", banner_phrase: "GoTo call", exes: &["g2mcomm.exe", "g2mstart.exe", "goto.exe", "gotomeeting.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\GoTo Meeting", "%LOCALAPPDATA%\\Programs\\GoTo"], default_on: true },
    CallApp { id: "ringcentral", name: "RingCentral", banner_phrase: "RingCentral call", exes: &["ringcentral.exe", "rcapp.exe", "glip.exe", "ringcentralphone.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\Programs\\RingCentral", "%LOCALAPPDATA%\\RingCentral"], default_on: true },
    CallApp { id: "chime", name: "Amazon Chime", banner_phrase: "Amazon Chime call", exes: &["chime.exe", "amazonchime.exe"], packages: &[], paths: &["%APPDATA%\\Chime", "%LOCALAPPDATA%\\Amazon Chime"], default_on: true },
    CallApp { id: "8x8", name: "8x8 Work", banner_phrase: "8x8 call", exes: &["8x8 work.exe", "8x8work.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\Programs\\8x8 Work", "%PROGRAMFILES%\\8x8 Work"], default_on: true },
    CallApp { id: "vonage", name: "Vonage", banner_phrase: "Vonage call", exes: &["vonage business.exe", "vonage.exe", "vbc.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\Programs\\Vonage Business"], default_on: true },
    CallApp { id: "dialpad", name: "Dialpad", banner_phrase: "Dialpad call", exes: &["dialpad.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\Programs\\Dialpad"], default_on: true },
    CallApp { id: "aircall", name: "Aircall", banner_phrase: "Aircall call", exes: &["aircall.exe", "aircallphone.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\Programs\\Aircall", "%LOCALAPPDATA%\\Aircall"], default_on: true },
    CallApp { id: "nextiva", name: "Nextiva", banner_phrase: "Nextiva call", exes: &["nextiva.exe", "nextivaone.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\Programs\\NextivaONE"], default_on: true },
    CallApp { id: "3cx", name: "3CX Phone", banner_phrase: "3CX call", exes: &["3cxdesktopapp.exe", "3cxphone.exe", "3cx.exe"], packages: &["3cx."], paths: &["%LOCALAPPDATA%\\Programs\\3CXDesktopApp", "%PROGRAMFILES%\\3CXPhone"], default_on: true },
    CallApp { id: "jabber", name: "Cisco Jabber", banner_phrase: "Cisco Jabber call", exes: &["ciscojabber.exe"], packages: &[], paths: &["%PROGRAMFILES(X86)%\\Cisco Systems\\Cisco Jabber\\CiscoJabber.exe"], default_on: true },
    CallApp { id: "mitel", name: "Mitel / MiCollab", banner_phrase: "Mitel call", exes: &["micollab.exe", "mitelconnect.exe", "mitel.exe"], packages: &[], paths: &["%PROGRAMFILES(X86)%\\Mitel", "%PROGRAMFILES%\\Mitel"], default_on: true },
    CallApp { id: "avaya", name: "Avaya Workplace", banner_phrase: "Avaya call", exes: &["avayaworkplace.exe", "avayaequinox.exe", "avayaone-xcommunicator.exe"], packages: &[], paths: &["%PROGRAMFILES(X86)%\\Avaya"], default_on: true },
    CallApp { id: "openphone", name: "OpenPhone / Quo", banner_phrase: "OpenPhone call", exes: &["openphone.exe", "quo.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\Programs\\OpenPhone", "%LOCALAPPDATA%\\Programs\\Quo"], default_on: true },
    CallApp { id: "genesys", name: "Genesys Cloud", banner_phrase: "Genesys call", exes: &["genesyscloud.exe", "purecloud.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\GenesysCloud"], default_on: true },
    CallApp { id: "talkdesk", name: "Talkdesk", banner_phrase: "Talkdesk call", exes: &["talkdesk.exe", "callbar.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\Programs\\Talkdesk"], default_on: true },
    CallApp { id: "bluejeans", name: "BlueJeans", banner_phrase: "BlueJeans meeting", exes: &["bluejeans.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\BlueJeans"], default_on: true },
    CallApp { id: "skype", name: "Skype", banner_phrase: "Skype call", exes: &["skype.exe", "lync.exe"], packages: &["microsoft.skypeapp_"], paths: &["%PROGRAMFILES(X86)%\\Microsoft\\Skype for Desktop\\Skype.exe"], default_on: true },
    CallApp { id: "sip", name: "SIP softphone (MicroSIP, Zoiper, Bria…)", banner_phrase: "SIP call", exes: &["microsip.exe", "zoiper.exe", "zoiper5.exe", "bria.exe", "briaenterprise.exe", "linphone.exe", "xlite.exe", "jitsi.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\MicroSIP\\microsip.exe", "%PROGRAMFILES%\\Zoiper5\\Zoiper5.exe", "%PROGRAMFILES%\\CounterPath\\Bria"], default_on: true },
    CallApp { id: "phonelink", name: "Phone Link", banner_phrase: "Phone Link call", exes: &["phoneexperiencehost.exe"], packages: &["microsoft.yourphone_"], paths: &["%LOCALAPPDATA%\\Packages\\Microsoft.YourPhone_8wekyb3d8bbwe"], default_on: true },
    CallApp { id: "gather", name: "Gather / Around / Tuple", banner_phrase: "Call", exes: &["gather.exe", "around.exe", "tuple.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\Programs\\Gather", "%LOCALAPPDATA%\\Programs\\Around"], default_on: true },
    CallApp { id: "discord", name: "Discord", banner_phrase: "Discord call", exes: &["discord.exe", "discordptb.exe", "discordcanary.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\Discord"], default_on: false },
    CallApp { id: "whatsapp", name: "WhatsApp", banner_phrase: "WhatsApp call", exes: &["whatsapp.exe"], packages: &["5319275a.whatsappdesktop_"], paths: &["%LOCALAPPDATA%\\Packages\\5319275A.WhatsAppDesktop_cv1g1gvanyjgm"], default_on: false },
    CallApp { id: "telegram", name: "Telegram", banner_phrase: "Telegram call", exes: &["telegram.exe"], packages: &["telegrammessengerllp.telegramdesktop_"], paths: &["%APPDATA%\\Telegram Desktop"], default_on: false },
    CallApp { id: "signal", name: "Signal", banner_phrase: "Signal call", exes: &["signal.exe"], packages: &[], paths: &["%LOCALAPPDATA%\\Programs\\signal-desktop\\Signal.exe"], default_on: false },
    CallApp { id: "viber", name: "Viber / Messenger / WeChat", banner_phrase: "Call", exes: &["viber.exe", "messenger.exe", "wechat.exe", "line.exe"], packages: &["facebook.317180b0bb486_"], paths: &["%LOCALAPPDATA%\\Viber\\Viber.exe", "%PROGRAMFILES%\\Tencent\\WeChat\\WeChat.exe"], default_on: false },
];

/// Original 14 app IDs from v0.4.13 so upgrading users keep their previous toggle choices while
/// automatically receiving newly added default_on meeting apps.
pub const LEGACY_APP_IDS: &[&str] = &[
    "teams", "zoom", "browser", "webex", "slack", "gotomeeting", "ringcentral",
    "phonelink", "3cx", "jabber", "dialpad", "discord", "whatsapp", "telegram",
];

const STORE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone";

/// Browser window title fragments that indicate a live call/meeting (never bare brand names like
/// "zoom", "slack", "microsoft teams", or "google meet" that match idle chat/inbox/docs tabs).
const BROWSER_LIVE_CALL_CUES: &[&str] = &[
    "meet - ", "meet – ", "meet.google.com/",
    "zoom meeting", "zoom workplace", "zoom webinar", "zoom web client", "app.zoom.us",
    "webex meeting", "webex webinar", "web.webex.com", "meet.webex.com",
    "slack huddle", "huddle |", "huddle -", "huddle –",
    "whereby.com", " - whereby", "jitsi meet", "meet.jit.si", "amazon chime",
    "ringcentral", "dialpad", "goto meeting", "gotomeeting", "8x8 meet", "8x8 work",
    "vonage", "aircall", "nextiva", "3cx web", "bluejeans", "riverside.fm",
    "gather.town", "around.co", "tuple.app", "bigbluebutton", "daily.co",
    "livestorm", "zoho meeting", "google voice", "openphone", "genesys cloud", "talkdesk",
    "teams meeting",
];

/// Non-call Microsoft Teams web tab prefixes (chat/calendar/files/etc.) that must NEVER trigger
/// a browser meeting just because Teams Web is open while another tab uses the mic.
const TEAMS_WEB_IDLE_PREFIXES: &[&str] = &[
    "chat |", "activity |", "calendar |", "files |", "teams |", "assignments |",
    "notifications |", "planner |", "approvals |", "calls |", "apps |", "workflows |",
];

/// Non-meeting browser tabs that frequently use the microphone (AI voice chats, dictation,
/// voice recorders, mic tests, language apps). When one of these is the foreground window of
/// the capturing browser, a background meeting tab in another window must NOT hijack detection.
const BROWSER_NON_CALL_VETOES: &[&str] = &[
    "chatgpt", "claude", "gemini", "perplexity", "copilot", "grok",
    "google docs", "google translate", "duolingo", "youtube", "loom",
    "voice recorder", "sound recorder", "mic test", "microphone test", "speech to text",
    "dictation", "notebooklm", "elevenlabs",
];

/// Dedicated desktop call/conferencing apps whose sustained active speaker/headset playback
/// (`eRender` >= 4 s) reliably indicates a live call even when the user joined with their mic muted.
/// Excludes generic browsers and chat/social apps (Discord, Slack, WhatsApp, Telegram, Viber) so
/// videos, voice notes, or notification sounds never trigger false call detection.
const MUTED_RENDER_CALL_APPS: &[&str] = &[
    "teams", "zoom", "webex", "gotomeeting", "ringcentral", "chime", "8x8", "vonage",
    "dialpad", "aircall", "nextiva", "3cx", "jabber", "mitel", "avaya", "openphone",
    "genesys", "talkdesk", "bluejeans", "skype", "sip", "phonelink", "gather",
];

/// Desktop call apps known to host audio inside a WebView2 (`msedgewebview2.exe`) helper process,
/// used only when corroborated by active call audio or an active call window title.
const WEBVIEW_HOST_APPS: &[&str] = &[
    "teams", "ringcentral", "slack", "3cx", "openphone", "dialpad", "aircall", "nextiva", "gotomeeting",
];

/// Minimum continuous mic (`eCapture`) duration before announcing a new call: ignores brief
/// 0.5–2 s mic probes, Bluetooth HFP profile switches, voice search, and accidental mic clicks.
const CAPTURE_SUSTAIN: Duration = Duration::from_secs(3);
const RENDER_SUSTAIN: Duration = Duration::from_secs(4);
/// How long an active `eRender` session stays treated as a live muted call across brief pauses
/// between speakers before a dead-silent WebView2/Chromium audio sink is treated as call-ended.
const RENDER_SILENCE_HOLD: Duration = Duration::from_secs(10);
const RENDER_PEAK_THRESHOLD: f32 = 0.0005;

/// Browser executables that have a confirmed active call on their current continuous mic session.
/// Scoped per executable (never process-wide) and cleared as soon as the executable releases the
/// mic or focuses a non-call voice tab, so closing a call tab or switching back to ChatGPT never
/// leaves call detection stuck on.
static BROWSER_CALL_EXES: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// Tracks when each app's continuous `eCapture` session was first seen so short mic blips never
/// start a meeting.
static CAPTURE_TRACK: Mutex<Option<HashMap<&'static str, Instant>>> = Mutex::new(None);
/// Tracks `(first_audible, last_audible)` for each dedicated call app with an active WASAPI
/// `eRender` session: ignores < 4 s notification dings AND ignores dead-silent sinks left open
/// after hanging up Teams/Zoom.
static RENDER_TRACK: Mutex<Option<HashMap<&'static str, (Instant, Instant)>>> = Mutex::new(None);
/// Dedupes call-detection diagnostics in `seda.log`.
static LAST_DIAG: Mutex<Option<String>> = Mutex::new(None);
/// Short-lived cache of running process basenames & paths (5 s) so active calls don't re-open
/// every running Windows process handle or clone hundreds of process strings on every poll tick.
type LiveProcs = Arc<(HashSet<String>, Vec<String>)>;
static LIVE_PROCS: Mutex<Option<(Instant, LiveProcs)>> = Mutex::new(None);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn open(parent: HKEY, path: &str) -> Option<HKEY> {
    let mut h = HKEY::default();
    let p = wide(path);
    (unsafe { RegOpenKeyExW(parent, PCWSTR(p.as_ptr()), Some(0), KEY_READ, &mut h) } == ERROR_SUCCESS).then_some(h)
}

fn subkeys(h: HKEY) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0.. {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let r = unsafe { RegEnumKeyExW(h, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
        if r == ERROR_NO_MORE_ITEMS {
            break;
        }
        if r == ERROR_MORE_DATA {
            continue;
        }
        if r != ERROR_SUCCESS {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    out
}

fn qword(h: HKEY, sub: &str, value: &str) -> Option<u64> {
    let (s, v) = (wide(sub), wide(value));
    let mut data = 0u64;
    let mut size = 8u32;
    let r = unsafe {
        RegGetValueW(h, PCWSTR(s.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_QWORD, None, Some(&mut data as *mut u64 as *mut _), Some(&mut size))
    };
    (r == ERROR_SUCCESS).then_some(data)
}

/// Every app Windows has seen using the mic: (key name, using it right now).
/// Key names are package family names, or exe paths with '#' for '\' under "NonPackaged".
fn mic_users() -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let Some(root) = open(HKEY_CURRENT_USER, STORE) else { return out };
    let mut scan = |h: HKEY, names: Vec<String>| {
        for n in names {
            if n == "NonPackaged" {
                continue;
            }
            let start = qword(h, &n, "LastUsedTimeStart");
            let stop = qword(h, &n, "LastUsedTimeStop");
            // In use when this start is newer than the last stop. A stop of 0 means it has not let go.
            let on = match (start, stop) {
                (Some(start), Some(stop)) => start > stop,
                (Some(start), None) => start != 0,
                _ => false,
            };
            out.push((n.to_lowercase(), on));
        }
    };
    scan(root, subkeys(root));
    if let Some(np) = open(root, "NonPackaged") {
        scan(np, subkeys(np));
        unsafe { let _ = RegCloseKey(np); }
    }
    unsafe { let _ = RegCloseKey(root); }
    out
}

fn matches(app: &CallApp, key: &str) -> bool {
    match key.rsplit_once('#') {
        Some((_, exe)) => app.exes.contains(&exe),
        None => app.packages.iter().any(|p| key.starts_with(p)),
    }
}

fn pid_exe_path(pid: u32) -> Option<String> {
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    let mut buf = [0u16; 520];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() };
    unsafe { let _ = CloseHandle(h); }
    ok.then(|| String::from_utf16_lossy(&buf[..len as usize]).to_lowercase())
}

/// Snapshot of live running process basenames (e.g. `zoom.exe`) and lowercased full paths, used to
/// ignore crashed apps whose ConsentStore `LastUsedTimeStop` stayed stuck at 0. Cached for 5 s.
fn running_processes() -> Option<LiveProcs> {
    if let Ok(cache) = LIVE_PROCS.lock() {
        if let Some((at, snap)) = cache.as_ref() {
            if at.elapsed() < Duration::from_secs(5) {
                return Some(Arc::clone(snap));
            }
        }
    }
    let mut pids = vec![0u32; 2048];
    let mut bytes = 0u32;
    unsafe {
        if EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut bytes).is_err() {
            return None;
        }
    }
    let count = (bytes as usize / 4).min(pids.len());
    let mut exes = HashSet::new();
    let mut paths = Vec::new();
    for &pid in &pids[..count] {
        if pid == 0 {
            continue;
        }
        if let Some(path) = pid_exe_path(pid) {
            if let Some((_, exe)) = path.rsplit_once('\\') {
                exes.insert(exe.to_string());
            }
            paths.push(path);
        }
    }
    if exes.is_empty() {
        return None;
    }
    let snap = Arc::new((exes, paths));
    if let Ok(mut cache) = LIVE_PROCS.lock() {
        *cache = Some((Instant::now(), Arc::clone(&snap)));
    }
    Some(snap)
}

fn is_alive(app: &CallApp, key: &str, live: &Option<LiveProcs>) -> bool {
    let Some(snap) = live else { return true };
    let (exes, paths) = snap.as_ref();
    if let Some((_, exe)) = key.rsplit_once('#') {
        return exes.contains(exe);
    }
    // Packaged Store app: alive if any of its known exes is running or any live process path
    // resides under its package prefix in WindowsApps.
    if app.exes.iter().any(|e| exes.contains(*e)) {
        return true;
    }
    let pkg_base = key.split('_').next().unwrap_or(key);
    !pkg_base.is_empty() && paths.iter().any(|p| p.contains(pkg_base))
}

/// Strip optional trailing browser name suffix (e.g. " - google chrome", " - microsoft edge").
fn strip_browser_suffix(title_lower: &str) -> &str {
    for sep in [" - ", " — ", " – "] {
        if let Some((head, tail)) = title_lower.rsplit_once(sep) {
            if matches!(
                tail.trim(),
                "google chrome" | "microsoft edge" | "mozilla firefox" | "brave" | "opera"
                    | "arc" | "vivaldi" | "zen browser" | "waterfox" | "librewolf" | "floorp"
            ) || tail.contains("microsoft\u{200b} edge")
            {
                return head.trim();
            }
        }
    }
    title_lower.trim()
}

fn is_browser_non_call_title(title_lower: &str) -> bool {
    let core = strip_browser_suffix(title_lower);
    if BROWSER_NON_CALL_VETOES.iter().any(|v| core.contains(v)) {
        return true;
    }
    if (core.contains("microsoft teams") || core.ends_with("| teams") || core.ends_with("- teams"))
        && TEAMS_WEB_IDLE_PREFIXES.iter().any(|p| core.starts_with(p))
    {
        return true;
    }
    false
}

/// Pure check whether a visible browser window title represents an active meeting/call rather than
/// idle chat, AI voice assistant, docs, or generic web browsing. Respects the user's selected
/// `enabled_apps` for chat apps (Discord, WhatsApp, Telegram, Viber/Messenger).
fn is_browser_call_title(title_lower: &str, enabled_apps: &[String]) -> bool {
    let core = strip_browser_suffix(title_lower);
    if core.is_empty() || is_browser_non_call_title(core) {
        return false;
    }
    if BROWSER_LIVE_CALL_CUES.iter().any(|cue| core.contains(cue)) {
        return true;
    }
    // Teams Web active meeting/call window (excluding idle Chat/Calendar/Activity/Files tabs).
    if (core.contains("microsoft teams") || core.contains("teams.microsoft.com") || core.contains("teams.live.com"))
        && !TEAMS_WEB_IDLE_PREFIXES.iter().any(|p| core.starts_with(p))
        && core != "microsoft teams"
    {
        return true;
    }
    // Optional chat apps in browser ONLY when the user explicitly enabled that app in Settings.
    let has = |id: &str| enabled_apps.iter().any(|e| e == id);
    if has("discord") && core.contains("discord") && (core.contains("voice") || core.contains("call") || core.contains("stage")) {
        return true;
    }
    if has("whatsapp") && core.contains("whatsapp") && core.contains("call") {
        return true;
    }
    if has("telegram") && core.contains("telegram") && core.contains("call") {
        return true;
    }
    if has("viber") && (core.contains("messenger") || core.contains("viber")) && core.contains("call") {
        return true;
    }
    false
}

/// Non-call veto including disabled optional chat apps so a user talking in an excluded browser
/// chat app (e.g., Discord/WhatsApp when toggled off) is not hijacked by another tab.
fn is_browser_veto_title(title_lower: &str, enabled_apps: &[String]) -> bool {
    if is_browser_non_call_title(title_lower) {
        return true;
    }
    let core = strip_browser_suffix(title_lower);
    let has = |id: &str| enabled_apps.iter().any(|e| e == id);
    (!has("discord") && core.contains("discord"))
        || (!has("whatsapp") && core.contains("whatsapp"))
        || (!has("telegram") && core.contains("telegram"))
        || (!has("viber") && (core.contains("messenger") || core.contains("viber")))
}

/// Pure evaluator over visible non-minimized windows `(exe_lower, title_lower, is_foreground)` for
/// the specific browser exe(s) currently holding an active microphone session.
fn evaluate_browser_windows(
    capturing_exes: &HashSet<&str>,
    windows: &[(String, String, bool)],
    enabled_apps: &[String],
) -> bool {
    let mut fg_call = false;
    let mut any_call = false;
    let mut any_veto = false;
    for (exe, title, is_fg) in windows {
        if !capturing_exes.contains(exe.as_str()) {
            continue;
        }
        if is_browser_veto_title(title, enabled_apps) {
            if *is_fg {
                return false;
            }
            any_veto = true;
        } else if is_browser_call_title(title, enabled_apps) {
            any_call = true;
            if *is_fg {
                fg_call = true;
            }
        }
    }
    // If a non-call voice tab (ChatGPT, Gemini, Docs, disabled chat app, etc.) is visible in the
    // SAME capturing browser exe — even after the user focuses Notepad or another app — only allow
    // a browser call if the call window itself is focused, preventing background tab-title spoofing.
    if any_veto {
        return fg_call;
    }
    any_call
}

/// Snapshot all visible, non-minimized top-level windows as `(exe_lower, title_lower, is_foreground)`.
fn visible_windows_snapshot() -> Vec<(String, String, bool)> {
    struct Ctx {
        fg: HWND,
        out: Vec<(String, String, bool)>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !unsafe { IsWindowVisible(hwnd).as_bool() } || unsafe { IsIconic(hwnd).as_bool() } {
            return BOOL(1);
        }
        let mut buf = [0u16; 256];
        let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if n <= 0 {
            return BOOL(1);
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
        if let Some(path) = pid_exe_path(pid) {
            if let Some((_, exe)) = path.rsplit_once('\\') {
                let title = String::from_utf16_lossy(&buf[..n as usize]).to_lowercase();
                let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
                ctx.out.push((exe.to_string(), title, hwnd == ctx.fg));
            }
        }
        BOOL(1)
    }
    let mut ctx = Ctx { fg: unsafe { GetForegroundWindow() }, out: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.out
}

/// Inspect visible non-minimized windows of CURRENTLY ACTIVE call app(s) for a 1-on-1 person's
/// name (e.g. `"Nikos Papadopoulos | Microsoft Teams"` or `"Call with Maria"`). Ignores idle
/// background call apps so a background Teams/Slack window never mislabels a Phone Link / 3CX call.
pub fn active_call_window_person(my_name: &str, enabled_apps: &[String]) -> Option<String> {
    let live_apps = active(enabled_apps);
    let active_exes: HashSet<&str> = live_apps
        .iter()
        .filter(|a| a.id != "browser")
        .flat_map(|a| a.exes.iter().copied())
        .collect();
    if active_exes.is_empty() {
        return None;
    }
    struct Ctx {
        fg: HWND,
        out: Vec<(String, String, bool)>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !unsafe { IsWindowVisible(hwnd).as_bool() } || unsafe { IsIconic(hwnd).as_bool() } {
            return BOOL(1);
        }
        let mut buf = [0u16; 256];
        let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if n <= 0 {
            return BOOL(1);
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
        if let Some(path) = pid_exe_path(pid) {
            if let Some((_, exe)) = path.rsplit_once('\\') {
                let title = String::from_utf16_lossy(&buf[..n as usize]);
                let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
                ctx.out.push((exe.to_string(), title, hwnd == ctx.fg));
            }
        }
        BOOL(1)
    }
    let mut ctx = Ctx { fg: unsafe { GetForegroundWindow() }, out: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    // Check foreground active-call window first, then any other visible window of the active call app.
    let mut best: Option<String> = None;
    for (exe, title, is_fg) in ctx.out {
        if !active_exes.contains(exe.as_str()) {
            continue;
        }
        if let Some(person) = crate::smart::extract_call_window_person(&title, my_name) {
            if is_fg {
                return Some(person);
            }
            if best.is_none() {
                best = Some(person);
            }
        }
    }
    best
}

fn is_self(key: &str) -> bool {
    key.ends_with("#seda.exe") || key.contains(".seda_")
}

fn is_webview_key(key: &str) -> bool {
    key.rsplit_once('#').is_some_and(|(_, exe)| exe == "msedgewebview2.exe")
}

/// One live Windows Core Audio WASAPI session (`AudioSessionStateActive`) on an active microphone
/// (`eCapture`) or speaker/headset (`eRender`) endpoint.
#[derive(Clone, Debug)]
struct AudioSession {
    pid: u32,
    exe: String,
    path: String,
    session_id: String,
    /// Instantaneous peak amplitude [0.0..1.0] from `IAudioMeterInformation::GetPeakValue()`.
    peak: f32,
}

/// RAII COM apartment guard: pairs every successful `CoInitializeEx` (`S_OK` / `S_FALSE`) with `CoUninitialize`.
pub struct ComGuard(bool);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize(); }
        }
    }
}

/// Initialize a multithreaded COM apartment once for a long-lived background thread (such as
/// `watch_calls`), avoiding repeated COM init/teardown churn on every poll tick.
pub fn init_thread_com() -> ComGuard {
    ComGuard(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
}

fn pwstr_to_string_and_free(p: PWSTR) -> String {
    if p.0.is_null() {
        return String::new();
    }
    let out = unsafe { p.to_string().unwrap_or_default() };
    unsafe { CoTaskMemFree(Some(p.0 as *const _)); }
    out
}

/// Enumerate every live (`AudioSessionStateActive`) non-system, non-Seda WASAPI session across
/// ALL active audio devices of direction `flow` (`eCapture` microphones or `eRender` speakers/headsets).
/// Returns `Some(sessions)` when WASAPI succeeded (authoritative for both call start AND call end),
/// or `None` only if COM/WASAPI initialization itself failed.
fn active_audio_sessions(flow: EDataFlow) -> Option<Vec<AudioSession>> {
    let self_pid = std::process::id();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    unsafe {
        let _com = ComGuard(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
        let enumerator = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let collection = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE).ok()?;
        let dev_count = collection.GetCount().unwrap_or(0);
        for d in 0..dev_count {
            let Ok(device) = collection.Item(d) else { continue };
            let Ok(mgr) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
            let Ok(sess_enum) = mgr.GetSessionEnumerator() else { continue };
            let sess_count = sess_enum.GetCount().unwrap_or(0);
            for s in 0..sess_count {
                let Ok(ctrl): Result<IAudioSessionControl, _> = sess_enum.GetSession(s) else { continue };
                if ctrl.GetState().ok() != Some(AudioSessionStateActive) {
                    continue;
                }
                let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else { continue };
                if ctrl2.IsSystemSoundsSession() == S_OK {
                    continue;
                }
                let pid = ctrl2.GetProcessId().unwrap_or(0);
                if pid == 0 || pid == self_pid {
                    continue;
                }
                let session_id = ctrl2
                    .GetSessionIdentifier()
                    .map(pwstr_to_string_and_free)
                    .unwrap_or_default()
                    .to_lowercase();
                let path = pid_exe_path(pid).unwrap_or_default();
                let exe = path.rsplit('\\').next().unwrap_or_default().to_string();
                if exe == "seda.exe" || session_id.contains(".seda_") {
                    continue;
                }
                // Default to 0.0 (silent) when the audio meter is unavailable so a dead-silent
                // session on an unsupported driver never pretends to be loud call playback.
                let peak = ctrl
                    .cast::<IAudioMeterInformation>()
                    .and_then(|m| m.GetPeakValue())
                    .unwrap_or(0.0);
                if seen.insert((pid, session_id.clone())) {
                    out.push(AudioSession { pid, exe, path, session_id, peak });
                } else if let Some(existing) = out.iter_mut().find(|x| x.pid == pid && x.session_id == session_id) {
                    existing.peak = existing.peak.max(peak);
                }
            }
        }
    }
    Some(out)
}

/// Snapshot `(pid -> (parent_pid, exe_lower))` via ToolHelp32 once per poll when WebView2 or
/// WASAPI needs ancestor attribution.
fn process_parent_map() -> HashMap<u32, (u32, String)> {
    let mut procs: HashMap<u32, (u32, String)> = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return procs;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
                procs.insert(entry.th32ProcessID, (entry.th32ParentProcessID, exe));
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    procs
}

/// Walk up to 8 ancestors of `pid` (skipping `msedgewebview2.exe` hops). Returns `None` if `pid`
/// belongs to Seda itself, otherwise `Some(ancestor_exes)`.
fn ancestors_for_pid(procs: &HashMap<u32, (u32, String)>, pid: u32, self_pid: u32) -> Option<HashSet<String>> {
    if pid == self_pid {
        return None;
    }
    let Some((ppid, exe)) = procs.get(&pid) else {
        return Some(HashSet::new());
    };
    if exe == "seda.exe" {
        return None;
    }
    let mut cur = *ppid;
    let mut out = HashSet::new();
    for _ in 0..8 {
        if cur == 0 || cur == pid {
            break;
        }
        if cur == self_pid {
            return None;
        }
        let Some((next_ppid, pexe)) = procs.get(&cur) else { break };
        if pexe == "seda.exe" {
            return None;
        }
        if pexe != "msedgewebview2.exe" {
            out.insert(pexe.clone());
        }
        if *next_ppid == cur {
            break;
        }
        cur = *next_ppid;
    }
    Some(out)
}

/// Pure ancestor walker: given `(pid -> (parent_pid, exe_lower))` and Seda's own PID, returns the
/// lowercased ancestor `.exe` names of every non-Seda `msedgewebview2.exe` process.
/// New Microsoft Teams, RingCentral, Slack, and other WebView2 apps often capture audio inside
/// their child `msedgewebview2.exe`, which Windows logs under `NonPackaged\...#msedgewebview2.exe`.
fn webview_parent_exes_from_map(procs: &HashMap<u32, (u32, String)>, self_pid: u32) -> HashSet<String> {
    let mut parents = HashSet::new();
    for (&pid, (_, exe)) in procs {
        if exe != "msedgewebview2.exe" {
            continue;
        }
        if let Some(anc) = ancestors_for_pid(procs, pid, self_pid) {
            parents.extend(anc);
        }
    }
    parents
}

/// Check whether a WASAPI `session_id` contains `exe` as a standalone path/token segment
/// (never matching `online.exe` for `line.exe` or `citizen.exe` for `zen.exe`).
fn session_id_matches_exe(session_id: &str, exe: &str) -> bool {
    let mut rest = session_id;
    while let Some(pos) = rest.find(exe) {
        let before_ok = pos == 0
            || matches!(rest.as_bytes()[pos - 1], b'\\' | b'/' | b'|' | b'!' | b'#' | b' ');
        let after_idx = pos + exe.len();
        let after_ok = after_idx == rest.len()
            || matches!(rest.as_bytes()[after_idx], b'%' | b'|' | b'\\' | b'/' | b' ' | b'\0');
        if before_ok && after_ok {
            return true;
        }
        rest = &rest[pos + 1..];
    }
    false
}

/// Pure matcher for a live WASAPI audio session against a `CallApp`, checking:
/// 1. Direct process exe name (`ms-teams.exe`, `zoom.exe`, …)
/// 2. MSIX package family prefix or delimited exe name embedded in `session_id` or `path`
/// 3. Non-Seda ancestor exe names (handles `msedgewebview2.exe` audio helpers spawned by Teams/Slack/RC).
fn match_audio_session(
    app: &CallApp,
    exe: &str,
    path: &str,
    session_id: &str,
    ancestors: &HashSet<String>,
) -> bool {
    if !exe.is_empty() && app.exes.contains(&exe) {
        return true;
    }
    if app.exes.iter().any(|e| ancestors.contains(*e)) {
        return true;
    }
    if app.packages.iter().any(|p| session_id.contains(p) || path.contains(p)) {
        return true;
    }
    if app.exes.iter().any(|e| session_id_matches_exe(session_id, e)) {
        return true;
    }
    false
}

/// Reject incoming-call ringtones, missed-call banners, and idle chat/home windows when checking
/// `eRender`-only muted calls so unanswered rings or non-call audio never activate the microphone.
fn is_ringing_window_title(title_lower: &str) -> bool {
    title_lower.contains("incoming call")
        || title_lower.contains("is calling")
        || title_lower.contains("calling...")
        || title_lower.contains("ringing")
        || title_lower.contains("missed call")
        || title_lower.contains("voicemail")
}

/// Explicit call-window title check for desktop apps (used for WebView2 fallback and `eRender`
/// muted-call corroboration so idle main windows or unanswered ringtones never false-trigger).
fn desktop_window_looks_like_call(app_id: &str, title_lower: &str) -> bool {
    if is_ringing_window_title(title_lower) {
        return false;
    }
    match app_id {
        "teams" => {
            !TEAMS_WEB_IDLE_PREFIXES.iter().any(|p| title_lower.starts_with(p))
                && title_lower != "microsoft teams"
                && (title_lower.contains("call")
                    || title_lower.contains("meeting")
                    || title_lower.contains(" | microsoft teams"))
        }
        "zoom" => {
            title_lower.contains("zoom meeting")
                || title_lower.contains("zoom webinar")
                || title_lower.contains("meeting")
        }
        "webex" => title_lower.contains("meeting") || title_lower.contains("call"),
        "slack" => title_lower.contains("huddle"),
        "skype" => title_lower.contains("call") || title_lower.contains("meeting"),
        "phonelink" => title_lower.contains("active call") || title_lower.contains("in call"),
        _ => title_lower.contains("call") || title_lower.contains("meeting") || title_lower.contains("phone"),
    }
}

/// Corroborate an `eRender`-only muted call against visible windows of that desktop app:
/// - Any visible incoming-call/ringing window immediately vetoes `eRender` detection.
/// - For apps with distinct idle vs. live-call window titles (`teams`, `zoom`, `webex`, `skype`,
///   `phonelink`), require at least one visible window to look like an active joined call.
fn render_call_corroborated(app: &CallApp, windows: &[(String, String, bool)]) -> bool {
    let app_wins: Vec<&str> = windows
        .iter()
        .filter(|(exe, _, _)| app.exes.contains(&exe.as_str()))
        .map(|(_, title, _)| title.as_str())
        .collect();
    if app_wins.iter().any(|t| is_ringing_window_title(t)) {
        return false;
    }
    if matches!(app.id, "teams" | "zoom" | "webex" | "skype" | "phonelink") {
        return app_wins.iter().any(|t| desktop_window_looks_like_call(app.id, t));
    }
    // Other dedicated SIP/telephony apps: require at least one visible non-ringing window if any exist.
    true
}

/// Filter out any WASAPI sessions belonging to Seda's own WebView2 child processes and
/// precompute ancestor exe sets once per session.
fn resolve_sessions<'a>(
    list: &'a [AudioSession],
    proc_map: &HashMap<u32, (u32, String)>,
    self_pid: u32,
) -> (Vec<(&'a AudioSession, HashSet<String>)>, bool) {
    let mut out = Vec::new();
    let mut saw_webview = false;
    for s in list {
        if s.exe == "msedgewebview2.exe" || s.exe.is_empty() {
            let Some(anc) = ancestors_for_pid(proc_map, s.pid, self_pid) else {
                continue; // owned by Seda
            };
            // Only flag generic-host reparented WebView2 (non-empty ancestors, all OS hosts);
            // empty ancestors (missing/orphaned parent) or identified non-call apps (Outlook,
            // Copilot, Widgets) must NEVER trigger the call-app fallback.
            if s.exe == "msedgewebview2.exe"
                && !anc.is_empty()
                && anc.iter().all(|a| matches!(a.as_str(), "svchost.exe" | "runtimebroker.exe" | "sihost.exe" | "explorer.exe" | "msedgewebview2.exe"))
            {
                saw_webview = true;
            }
            out.push((s, anc));
        } else {
            out.push((s, HashSet::new()));
        }
    }
    (out, saw_webview)
}

/// Test mode only: pretend this app (an id from APPS) is on a call.
pub static TEST_ACTIVE: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);

/// Clear cached call-detection state (e.g. when the user changes Call apps or disables detection).
pub fn reset_tracking() {
    if let Ok(mut g) = BROWSER_CALL_EXES.lock() {
        *g = None;
    }
    if let Ok(mut g) = CAPTURE_TRACK.lock() {
        *g = None;
    }
    if let Ok(mut g) = RENDER_TRACK.lock() {
        *g = None;
    }
}

/// Pure state updater for sustained mic (`eCapture`) call tracking: requires an app's capture
/// session to remain active continuously for `>= CAPTURE_SUSTAIN` (3 s) before firing, eliminating
/// brief device probes, Bluetooth HFP switches, and short voice searches.
fn update_capture_track(
    map: &mut HashMap<&'static str, Instant>,
    present: &HashSet<&'static str>,
    now: Instant,
) -> HashSet<&'static str> {
    map.retain(|id, _| present.contains(id));
    let mut ready = HashSet::new();
    for &id in present {
        let first = *map.entry(id).or_insert(now);
        if now.duration_since(first) >= CAPTURE_SUSTAIN {
            ready.insert(id);
        }
    }
    ready
}

/// Pure state updater for sustained audible `eRender` call tracking:
/// - Drops any app whose `eRender` session closed (instant hang-up detection).
/// - Starts tracking only when audible (`peak > RENDER_PEAK_THRESHOLD`), ignoring dead-silent sinks.
/// - Reports an app active once audible for `>= RENDER_SUSTAIN` (4 s) and keeps it active across
///   natural speech pauses up to `RENDER_SILENCE_HOLD` (10 s), then drops it cleanly when silent.
fn update_render_track(
    map: &mut HashMap<&'static str, (Instant, Instant)>,
    present: &HashSet<&'static str>,
    audible: &HashSet<&'static str>,
    now: Instant,
) -> HashSet<&'static str> {
    const PRE_SUSTAIN_SILENCE_MAX: Duration = Duration::from_millis(1200);
    // Session closed -> remove immediately so call-end stops cleanly.
    map.retain(|id, _| present.contains(id));
    let mut ready = HashSet::new();
    for &id in present {
        if audible.contains(id) {
            let entry = map.entry(id).or_insert((now, now));
            entry.1 = now;
            if now.duration_since(entry.0) >= RENDER_SUSTAIN {
                ready.insert(id);
            }
        } else if let Some(&(first, last)) = map.get(id) {
            let sustained = last.duration_since(first) >= RENDER_SUSTAIN;
            let silent_for = now.duration_since(last);
            if sustained && silent_for <= RENDER_SILENCE_HOLD {
                ready.insert(id);
            } else if (!sustained && silent_for > PRE_SUSTAIN_SILENCE_MAX) || silent_for > RENDER_SILENCE_HOLD {
                // Drop pre-sustain entries after >2.5 s silence so two spaced notification dings
                // cannot accumulate wall time past RENDER_SUSTAIN and trigger a false call.
                map.remove(id);
            }
        }
    }
    ready
}

fn log_diag_once(msg: String) {
    if let Ok(mut last) = LAST_DIAG.lock() {
        if last.as_deref() == Some(msg.as_str()) {
            return;
        }
        *last = Some(msg.clone());
    }
    if !msg.is_empty() {
        crate::log::log(msg);
    }
}

/// Enabled call apps active right now (Seda itself never counts), using live Windows Core Audio
/// WASAPI as the authoritative source of truth for BOTH call start AND call end:
/// 1. Live WASAPI capture (`eCapture`) sustained >= 3 s across active mics/headsets, strictly
///    limited to `enabled_apps` selected by the user.
/// 2. For browser calls (`"browser"` enabled), requires an active live-call window in the SAME
///    browser exe holding the mic (never matching idle chat/AI/docs tabs or another browser).
/// 3. Sustained audible (>= 4 s, real peak > 0.0005) WASAPI playback (`eRender`) on dedicated
///    enabled desktop call apps so muted calls start AND silent sinks after hanging up stop.
/// 4. Windows Privacy Registry `ConsentStore\microphone` is used ONLY as a fallback when WASAPI
///    enumeration fails.
pub fn active(enabled_apps: &[String]) -> Vec<&'static CallApp> {
    let is_enabled = |id: &str| enabled_apps.iter().any(|e| e == id);
    if enabled_apps.is_empty() && TEST_ACTIVE.lock().is_none() {
        reset_tracking();
        return Vec::new();
    }

    let cap_opt = active_audio_sessions(eCapture);
    let wasapi_ok = cap_opt.is_some();
    let capture_sessions = cap_opt.unwrap_or_default();
    let any_muted_render_enabled = enabled_apps.iter().any(|e| MUTED_RENDER_CALL_APPS.contains(&e.as_str()));
    let render_sessions = if any_muted_render_enabled {
        active_audio_sessions(eRender).unwrap_or_default()
    } else {
        Vec::new()
    };
    let users: Vec<String> = if wasapi_ok {
        Vec::new()
    } else {
        mic_users()
            .into_iter()
            .filter(|(k, on)| *on && !is_self(k))
            .map(|(k, _)| k)
            .collect()
    };
    let test = TEST_ACTIVE.lock().clone();

    let self_pid = std::process::id();
    // Only take a full ToolHelp32 process-tree snapshot when a WebView2 helper process is actually
    // active (not whenever an unrelated protected/system audio process hides its exe path).
    let need_proc_map = users.iter().any(|k| is_webview_key(k))
        || capture_sessions.iter().any(|s| s.exe == "msedgewebview2.exe")
        || render_sessions.iter().any(|s| s.exe == "msedgewebview2.exe");
    let proc_map = if need_proc_map { process_parent_map() } else { HashMap::new() };

    let webview_mic_reg = users.iter().any(|k| is_webview_key(k));
    let wv_parents = if webview_mic_reg {
        webview_parent_exes_from_map(&proc_map, self_pid)
    } else {
        HashSet::new()
    };

    let (cap_resolved, webview_mic_wasapi) = resolve_sessions(&capture_sessions, &proc_map, self_pid);
    let (ren_resolved, _) = resolve_sessions(&render_sessions, &proc_map, self_pid);

    let any_reg_candidate = !wasapi_ok && (users.iter().any(|k| APPS.iter().any(|a| is_enabled(a.id) && matches(a, k))) || !wv_parents.is_empty());
    let live = if any_reg_candidate {
        running_processes()
    } else {
        if let Ok(mut cache) = LIVE_PROCS.lock() {
            *cache = None;
        }
        None
    };

    let now = Instant::now();

    // Track sustained audible playback on ENABLED dedicated desktop call apps so muted calls
    // auto-start AND dead-silent sinks after hanging up auto-stop, corroborated against visible
    // windows so unanswered incoming call ringtones or idle app playback never activate the mic.
    let mut windows_cache: Option<Vec<(String, String, bool)>> = None;
    let mut render_present: HashSet<&'static str> = HashSet::new();
    let mut render_audible: HashSet<&'static str> = HashSet::new();
    for a in APPS.iter().filter(|a| is_enabled(a.id) && MUTED_RENDER_CALL_APPS.contains(&a.id)) {
        let mut matched_present = false;
        let mut matched_audible = false;
        for (s, anc) in &ren_resolved {
            if match_audio_session(a, &s.exe, &s.path, &s.session_id, anc) {
                matched_present = true;
                if s.peak > RENDER_PEAK_THRESHOLD {
                    matched_audible = true;
                }
            }
        }
        if matched_present {
            let wins = windows_cache.get_or_insert_with(visible_windows_snapshot);
            if render_call_corroborated(a, wins) {
                render_present.insert(a.id);
                if matched_audible {
                    render_audible.insert(a.id);
                }
            }
        }
    }
    let sustained_render: HashSet<&'static str> = {
        let mut guard = RENDER_TRACK.lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        update_render_track(map, &render_present, &render_audible, now)
    };

    // First pass: collect raw capture candidates among ENABLED apps (so sustained capture tracking
    // ignores < 3 s mic probes / Bluetooth HFP switches / voice commands).
    let mut capture_candidates: HashSet<&'static str> = HashSet::new();
    let mut browser_capturing_exes: HashSet<&str> = HashSet::new();
    let mut browser_eval_matched = false;
    let mut browser_veto_focused = false;

    for a in APPS.iter().filter(|a| is_enabled(a.id)) {
        let matched_caps: Vec<&AudioSession> = cap_resolved
            .iter()
            .filter(|(s, anc)| match_audio_session(a, &s.exe, &s.path, &s.session_id, anc))
            .map(|(s, _)| *s)
            .collect();
        let via_wasapi_cap = !matched_caps.is_empty();
        let via_reg = !wasapi_ok && users.iter().any(|k| matches(a, k) && is_alive(a, k, &live));
        let via_webview = !wasapi_ok && !wv_parents.is_empty() && a.exes.iter().any(|exe| wv_parents.contains(*exe));
        if !via_wasapi_cap && !via_reg && !via_webview {
            continue;
        }
        if a.id == "browser" {
            for s in &matched_caps {
                if !s.exe.is_empty() {
                    browser_capturing_exes.insert(s.exe.as_str());
                }
            }
            if browser_capturing_exes.is_empty() {
                for k in &users {
                    if let Some((_, exe)) = k.rsplit_once('#') {
                        if let Some(&known) = a.exes.iter().find(|&&e| e == exe) {
                            browser_capturing_exes.insert(known);
                        }
                    }
                }
            }
            let wins = windows_cache.get_or_insert_with(visible_windows_snapshot);
            browser_veto_focused = wins.iter().any(|(exe, title, is_fg)| {
                *is_fg
                    && browser_capturing_exes.contains(exe.as_str())
                    && is_browser_veto_title(title, enabled_apps)
            });
            if evaluate_browser_windows(&browser_capturing_exes, wins, enabled_apps) {
                browser_eval_matched = true;
                capture_candidates.insert(a.id);
            } else if !browser_veto_focused {
                // Keep a previously confirmed browser call active ONLY for the exact browser exe
                // that already confirmed a call and only while the user has not focused a vetoed
                // non-call voice tab in that browser.
                let latched = BROWSER_CALL_EXES
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .is_some_and(|set| browser_capturing_exes.iter().any(|e| set.contains(*e)));
                if latched {
                    capture_candidates.insert(a.id);
                }
            }
        } else {
            capture_candidates.insert(a.id);
        }
    }

    // Last-resort corroborated fallback for DCOM/svchost-reparented WebView2 calls: ONLY matches
    // an ENABLED WebView2 host app that ALSO has either audible speaker playback OR a visible
    // call-specific window title (never an idle Teams/Slack main window).
    if capture_candidates.is_empty() && (webview_mic_wasapi || (!wasapi_ok && webview_mic_reg)) {
        let wins = windows_cache.get_or_insert_with(visible_windows_snapshot);
        for a in APPS.iter().filter(|a| is_enabled(a.id) && WEBVIEW_HOST_APPS.contains(&a.id)) {
            let corroborated_audio = render_audible.contains(a.id);
            let corroborated_window = wins.iter().any(|(exe, title, _)| {
                a.exes.contains(&exe.as_str()) && desktop_window_looks_like_call(a.id, title)
            });
            if corroborated_audio || corroborated_window {
                capture_candidates.insert(a.id);
            }
        }
    }

    let sustained_capture: HashSet<&'static str> = {
        let mut guard = CAPTURE_TRACK.lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        update_capture_track(map, &capture_candidates, now)
    };

    {
        let mut guard = BROWSER_CALL_EXES.lock().unwrap_or_else(|e| e.into_inner());
        let set = guard.get_or_insert_with(HashSet::new);
        // Drop any browser exe that released the mic or focused a vetoed non-call voice tab.
        set.retain(|exe| browser_capturing_exes.contains(exe.as_str()));
        if browser_veto_focused {
            for exe in &browser_capturing_exes {
                set.remove(*exe);
            }
        } else if sustained_capture.contains("browser") && browser_eval_matched {
            for exe in &browser_capturing_exes {
                set.insert((*exe).to_string());
            }
        }
    }

    let out: Vec<&'static CallApp> = APPS
        .iter()
        .filter(|a| {
            if test.as_deref() == Some(a.id) {
                return true;
            }
            if !is_enabled(a.id) {
                return false;
            }
            sustained_capture.contains(a.id) || sustained_render.contains(a.id)
        })
        .collect();

    // Emit one deduped diagnostic line whenever active mic/capture sessions appear without matching
    // any call app, so `seda.log` immediately reveals unknown exes/package IDs on user PCs.
    if out.is_empty() && (!cap_resolved.is_empty() || !users.is_empty()) {
        let mut items: Vec<String> = cap_resolved
            .iter()
            .map(|(s, anc)| {
                if anc.is_empty() {
                    format!("wasapi:{}(pid={})", s.exe, s.pid)
                } else {
                    let mut a: Vec<&str> = anc.iter().map(String::as_str).collect();
                    a.sort();
                    format!("wasapi:{}[{}]", s.exe, a.join(","))
                }
            })
            .collect();
        for k in &users {
            let short = k.rsplit_once('#').map(|(_, e)| e).unwrap_or(k.as_str());
            items.push(format!("reg:{short}"));
        }
        items.sort();
        items.dedup();
        log_diag_once(format!("mic active (no call app matched): {}", items.join(", ")));
    } else if !out.is_empty() {
        let reasons: Vec<String> = out
            .iter()
            .map(|a| {
                let via = if test.as_deref() == Some(a.id) {
                    "test"
                } else if sustained_capture.contains(a.id) {
                    "mic"
                } else {
                    "speaker"
                };
                format!("{}:{via}", a.id)
            })
            .collect();
        log_diag_once(format!("call audio active: {}", reasons.join(", ")));
    } else {
        log_diag_once(String::new());
    }

    out
}

/// For "seda --calls": what Windows reports, to check detection on a PC.
pub fn report() -> String {
    let mut s = String::from("Call apps:\n");
    for a in apps() {
        s += &format!("  {:<28} {}\n", a.name, if a.installed { "installed" } else { "-" });
    }
    s += "Active WASAPI capture (mic) sessions right now:\n";
    let caps = active_audio_sessions(eCapture).unwrap_or_default();
    if caps.is_empty() {
        s += "  (none)\n";
    } else {
        for c in &caps {
            s += &format!("  * pid={} exe={} peak={:.4} id={}\n", c.pid, c.exe, c.peak, c.session_id);
        }
    }
    s += "Active WASAPI render (speaker/headset) sessions right now:\n";
    let rens = active_audio_sessions(eRender).unwrap_or_default();
    if rens.is_empty() {
        s += "  (none)\n";
    } else {
        for r in &rens {
            s += &format!("  * pid={} exe={} peak={:.4} id={}\n", r.pid, r.exe, r.peak, r.session_id);
        }
    }
    s += "Apps Windows has seen using the mic (* = right now):\n";
    for (k, on) in mic_users() {
        s += &format!("  {} {}\n", if on { "*" } else { " " }, k);
    }
    s
}

pub fn by_id(id: &str) -> Option<&'static CallApp> {
    APPS.iter().find(|a| a.id == id)
}

#[derive(Serialize)]
pub struct AppInfo {
    id: &'static str,
    name: &'static str,
    installed: bool,
}

/// The call apps, and whether each is on this PC (installed, running, or seen using the mic before).
pub fn apps() -> Vec<AppInfo> {
    let seen: Vec<String> = mic_users().into_iter().map(|(k, _)| k).collect();
    let live = running_processes();
    let expand = |p: &str| {
        let mut s = p.to_string();
        for var in ["LOCALAPPDATA", "APPDATA", "PROGRAMFILES(X86)", "PROGRAMFILES"] {
            s = s.replace(&format!("%{var}%"), &std::env::var(var).unwrap_or_default());
        }
        s
    };
    APPS.iter()
        .map(|a| {
            let running = live.as_ref().is_some_and(|snap| a.exes.iter().any(|e| snap.0.contains(*e)));
            AppInfo {
                id: a.id,
                name: a.name,
                installed: running || seen.iter().any(|k| matches(a, k)) || a.paths.iter().any(|p| std::path::Path::new(&expand(p)).exists()),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webview_parent_attribution_maps_teams_and_skips_seda() {
        let mut procs = HashMap::new();
        procs.insert(100, (1, "explorer.exe".into()));
        procs.insert(200, (100, "ms-teams.exe".into()));
        procs.insert(201, (200, "msedgewebview2.exe".into()));
        procs.insert(202, (201, "msedgewebview2.exe".into()));
        procs.insert(300, (100, "seda.exe".into()));
        procs.insert(301, (300, "msedgewebview2.exe".into()));
        let parents = webview_parent_exes_from_map(&procs, 300);
        assert!(parents.contains("ms-teams.exe"));
        assert!(!parents.contains("seda.exe"));
        assert!(is_webview_key("c:#program files (x86)#microsoft#edgewebview#application#151#msedgewebview2.exe"));
        assert!(!is_webview_key("c:#program files#google#chrome#application#chrome.exe"));
    }

    #[test]
    fn wasapi_session_matching_covers_new_teams_msix_webview2_and_excludes_browser_from_muted_render() {
        let teams = by_id("teams").expect("teams entry");
        let empty = HashSet::new();
        // Direct New Teams exe
        assert!(match_audio_session(teams, "ms-teams.exe", "c:\\program files\\windowsapps\\msteams\\ms-teams.exe", "", &empty));
        // MSIX session_id match even when exe is hidden / AppContainer
        assert!(match_audio_session(teams, "", "", "{0.0.1.00000000}|msteams_8wekyb3d8bbwe!msteams", &empty));
        // WebView2 helper process whose ancestor is ms-teams.exe
        let mut anc = HashSet::new();
        anc.insert("ms-teams.exe".to_string());
        assert!(match_audio_session(teams, "msedgewebview2.exe", "", "", &anc));
        // Non-call app never matches Teams
        assert!(!match_audio_session(teams, "spotify.exe", "c:\\spotify.exe", "spotify", &empty));
        // Browser and chat apps must NOT trigger from speaker playback (eRender) alone
        assert!(MUTED_RENDER_CALL_APPS.contains(&"teams"));
        assert!(MUTED_RENDER_CALL_APPS.contains(&"zoom"));
        assert!(!MUTED_RENDER_CALL_APPS.contains(&"browser"));
        assert!(!MUTED_RENDER_CALL_APPS.contains(&"discord"));
        assert!(!MUTED_RENDER_CALL_APPS.contains(&"whatsapp"));
    }

    #[test]
    fn render_track_detects_muted_call_and_drops_silent_or_closed_sink() {
        let mut map = HashMap::new();
        let mut present = HashSet::new();
        let mut audible = HashSet::new();
        let empty = HashSet::new();
        present.insert("teams");
        audible.insert("teams");

        let t0 = Instant::now();
        // t=0: just started speaking (< 4 s) -> not ready yet (ignores notification dings).
        assert!(update_render_track(&mut map, &present, &audible, t0).is_empty());
        // t=5s: sustained audible call -> active!
        assert!(update_render_track(&mut map, &present, &audible, t0 + Duration::from_secs(5)).contains("teams"));
        // t=11s (6s pause while muted): still held active.
        assert!(update_render_track(&mut map, &present, &empty, t0 + Duration::from_secs(11)).contains("teams"));
        // t=16s (11s dead-silent WebView2 sink left open after hang-up): dropped -> auto-stop triggers!
        assert!(update_render_track(&mut map, &present, &empty, t0 + Duration::from_secs(16)).is_empty());

        // Session closes completely -> drops immediately.
        let _ = update_render_track(&mut map, &present, &audible, t0 + Duration::from_secs(20));
        assert!(update_render_track(&mut map, &present, &audible, t0 + Duration::from_secs(25)).contains("teams"));
        assert!(update_render_track(&mut map, &empty, &empty, t0 + Duration::from_secs(26)).is_empty());
    }

    #[test]
    fn render_track_rejects_spaced_notification_dings() {
        let mut map = HashMap::new();
        let present = HashSet::from(["teams"]);
        let audible = HashSet::from(["teams"]);
        let empty = HashSet::new();
        let t0 = Instant::now();
        // Ding #1 at t=0
        assert!(update_render_track(&mut map, &present, &audible, t0).is_empty());
        // Silence for 3s (> 2.5s pre-sustain timeout) drops the entry.
        assert!(update_render_track(&mut map, &present, &empty, t0 + Duration::from_secs(3)).is_empty());
        // Ding #2 at t=6s starts fresh and must NOT falsely trigger a call.
        assert!(update_render_track(&mut map, &present, &audible, t0 + Duration::from_secs(6)).is_empty());
    }

    #[test]
    fn resolve_sessions_only_flags_unattributed_webview2() {
        let mut procs = HashMap::new();
        procs.insert(100, (1, "outlook.exe".into()));
        procs.insert(101, (100, "msedgewebview2.exe".into()));
        procs.insert(200, (1, "svchost.exe".into()));
        procs.insert(201, (200, "msedgewebview2.exe".into()));

        let outlook_sess = vec![AudioSession { pid: 101, exe: "msedgewebview2.exe".into(), path: String::new(), session_id: String::new(), peak: 0.2 }];
        let (_, saw_wv_outlook) = resolve_sessions(&outlook_sess, &procs, 999);
        assert!(!saw_wv_outlook, "Outlook-owned WebView2 must not trigger generic call fallback");

        let svchost_sess = vec![AudioSession { pid: 201, exe: "msedgewebview2.exe".into(), path: String::new(), session_id: String::new(), peak: 0.2 }];
        let (_, saw_wv_svchost) = resolve_sessions(&svchost_sess, &procs, 999);
        assert!(saw_wv_svchost, "svchost-parented WebView2 should allow fallback");

        // Orphan/unresolvable WebView2 (empty ancestors) must NOT vacuously trigger fallback.
        let orphan_sess = vec![AudioSession { pid: 555, exe: "msedgewebview2.exe".into(), path: String::new(), session_id: String::new(), peak: 0.2 }];
        let (_, saw_wv_orphan) = resolve_sessions(&orphan_sess, &procs, 999);
        assert!(!saw_wv_orphan, "empty ancestor set must not trigger WebView2 fallback");
    }

    #[test]
    fn browser_call_detection_blocks_non_calls_cross_browser_bleed_and_disabled_chat_apps() {
        let enabled_default: Vec<String> = vec!["teams".into(), "zoom".into(), "browser".into(), "slack".into()];
        let chrome: HashSet<&str> = HashSet::from(["chrome.exe"]);

        // Non-call pages, idle chat tabs, bare brand words, and landing pages must NOT trigger.
        for title in [
            "chatgpt - google chrome",
            "gemini - google chrome",
            "chat | microsoft teams - google chrome",
            "calendar | microsoft teams - google chrome",
            "activity | microsoft teams - google chrome",
            "general - acme - slack - google chrome",
            "whatsapp - google chrome",
            "zoom support - google chrome",
            "css zoom property - mdn - google chrome",
            "google meet - google chrome",
            "conference schedule 2026 - google chrome",
            "my email web client - google chrome",
        ] {
            assert!(!is_browser_call_title(title, &enabled_default), "false positive on title: {title}");
        }

        // Real active browser meetings MUST match.
        for title in [
            "meet - abc-defg-hij - google chrome",
            "sprint sync | microsoft teams - google chrome",
            "zoom meeting - google chrome",
            "slack huddle - engineering - google chrome",
            "jitsi meet - google chrome",
        ] {
            assert!(is_browser_call_title(title, &enabled_default), "missed live meeting title: {title}");
        }

        // Cross-browser isolation: Chrome using mic must NOT match a meeting open in Edge.
        let edge_meet = vec![("msedge.exe".into(), "meet - abc-defg-hij - microsoft edge".into(), false)];
        assert!(!evaluate_browser_windows(&chrome, &edge_meet, &enabled_default));

        // Foreground non-call veto: ChatGPT in foreground Chrome blocks a stale background Meet window.
        let fg_chatgpt_bg_meet = vec![
            ("chrome.exe".into(), "chatgpt - google chrome".into(), true),
            ("chrome.exe".into(), "meet - abc-defg-hij - google chrome".into(), false),
        ];
        assert!(!evaluate_browser_windows(&chrome, &fg_chatgpt_bg_meet, &enabled_default));

        // Background non-call veto survives focus leaving the browser (e.g. clicking Notepad):
        // an untrusted background tab titled "Zoom Meeting" must NOT hijack a ChatGPT voice tab.
        let notepad_focus_chatgpt_and_spoof = vec![
            ("chrome.exe".into(), "chatgpt - google chrome".into(), false),
            ("chrome.exe".into(), "zoom meeting - google chrome".into(), false),
        ];
        assert!(!evaluate_browser_windows(&chrome, &notepad_focus_chatgpt_and_spoof, &enabled_default));

        // Generic webpage phrases ("video call", "on a call") must NOT match as live call cues.
        assert!(!is_browser_call_title("how to start a video call - blog - google chrome", &enabled_default));
        assert!(!is_browser_call_title("always on a call - news - google chrome", &enabled_default));

        // Discord/WhatsApp in browser respect Settings toggles.
        assert!(!is_browser_call_title("discord | voice connected - google chrome", &enabled_default));
        let mut with_discord = enabled_default.clone();
        with_discord.push("discord".into());
        assert!(is_browser_call_title("discord | voice connected - google chrome", &with_discord));

        // Unanswered ringtones and idle Teams/Zoom windows must NOT corroborate eRender-only calls.
        let teams = by_id("teams").unwrap();
        let ringing = vec![("ms-teams.exe".into(), "incoming call from alice | microsoft teams".into(), false)];
        assert!(!render_call_corroborated(teams, &ringing));
        let idle = vec![("ms-teams.exe".into(), "chat | microsoft teams".into(), false)];
        assert!(!render_call_corroborated(teams, &idle));
        let live = vec![("ms-teams.exe".into(), "weekly sync | microsoft teams".into(), false)];
        assert!(render_call_corroborated(teams, &live));
    }

    #[test]
    fn capture_track_sustains_3s_and_boundaries_block_substring_exes() {
        let mut map = HashMap::new();
        let present = HashSet::from(["teams"]);
        let empty = HashSet::new();
        let t0 = Instant::now();
        assert!(update_capture_track(&mut map, &present, t0).is_empty());
        assert!(update_capture_track(&mut map, &present, t0 + Duration::from_secs(2)).is_empty());
        assert!(update_capture_track(&mut map, &present, t0 + Duration::from_secs(3)).contains("teams"));
        assert!(update_capture_track(&mut map, &empty, t0 + Duration::from_secs(4)).is_empty());
        assert!(update_capture_track(&mut map, &present, t0 + Duration::from_secs(5)).is_empty());

        // Delimited exe matching in WASAPI session IDs
        assert!(!session_id_matches_exe(r"{0.0.1}|\device\online.exe%b123", "line.exe"));
        assert!(!session_id_matches_exe(r"{0.0.1}|\device\citizen.exe%b123", "zen.exe"));
        assert!(session_id_matches_exe(r"{0.0.1}|\device\line.exe%b123", "line.exe"));

        // Desktop WebView2 call window check rejects idle main windows
        assert!(!desktop_window_looks_like_call("teams", "chat | microsoft teams"));
        assert!(!desktop_window_looks_like_call("teams", "microsoft teams"));
        assert!(desktop_window_looks_like_call("teams", "weekly sync | microsoft teams"));
        assert!(!desktop_window_looks_like_call("slack", "general - acme - slack"));
        assert!(desktop_window_looks_like_call("slack", "huddle - general - slack"));
    }
}
