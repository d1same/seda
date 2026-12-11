//! Call detection. Windows keeps a list of every app that has used the microphone, with
//! "started using" / "stopped using" times (the same data behind the mic icon in the taskbar).
//! An app whose stop time is 0 is using the mic right now. If that app is a call app, a call
//! has probably started.
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HWND, LPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_QWORD, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible};
use windows::core::{BOOL, PCWSTR, PWSTR};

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
    CallApp { id: "teams", name: "Microsoft Teams", banner_phrase: "Microsoft Teams call", exes: &["ms-teams.exe", "teams.exe", "msteams.exe"], packages: &["msteams_", "microsoftteams_"], paths: &["%LOCALAPPDATA%\\Microsoft\\Teams", "%LOCALAPPDATA%\\Packages\\MSTeams_8wekyb3d8bbwe", "%LOCALAPPDATA%\\Packages\\MicrosoftTeams_8wekyb3d8bbwe"], default_on: true },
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

/// Visible browser window title fragments that indicate a live call/meeting rather than voice search
/// or AI chat (ChatGPT Voice, Duolingo, Loom, etc.).
const BROWSER_CALL_CUES: &[&str] = &[
    "meet - ", "meet.", "google meet", "meet.google", "microsoft teams", "| teams", " - teams",
    "zoom", "webex", "huddle", "discord", "whereby", "jitsi", "amazon chime", "chime",
    "ringcentral", "dialpad", "goto meeting", "gotomeeting", "8x8", "vonage", "aircall",
    "nextiva", "3cx", "web client", "bluejeans", "riverside", "gather", "around", "tuple",
    "facetime", "skype", "slack", "whatsapp", "telegram", "messenger",
    "bigbluebutton", "daily.co", "livestorm", "zoho meeting", "google voice",
    "openphone", "genesys", "talkdesk", "webinar", "video call", "voice call",
    "conference", "meeting", "in a call", "on a call", "call with",
];

/// True while a browser call has been confirmed on the current continuous browser-mic session.
/// Staying true until the browser actually releases the mic means switching to Gmail/Docs/Jira
/// tabs mid-call never kills automatic recording after 30 seconds.
static BROWSER_CALL_ACTIVE: AtomicBool = AtomicBool::new(false);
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

fn browser_window_in_call(browser_exes: &[&str]) -> bool {
    struct Ctx<'a> {
        exes: &'a [&'a str],
        found: bool,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut Ctx<'_>) };
        if ctx.found {
            return BOOL(0);
        }
        if !unsafe { IsWindowVisible(hwnd).as_bool() } {
            return BOOL(1);
        }
        let mut buf = [0u16; 256];
        let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if n <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buf[..n as usize]).to_lowercase();
        if !BROWSER_CALL_CUES.iter().any(|cue| title.contains(cue)) {
            return BOOL(1);
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
        if let Some(path) = pid_exe_path(pid) {
            if let Some((_, exe)) = path.rsplit_once('\\') {
                if ctx.exes.contains(&exe) {
                    ctx.found = true;
                    return BOOL(0);
                }
            }
        }
        BOOL(1)
    }
    let mut ctx = Ctx { exes: browser_exes, found: false };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.found
}

fn is_self(key: &str) -> bool {
    key.ends_with("#seda.exe") || key.starts_with("disame.seda_")
}

fn is_webview_key(key: &str) -> bool {
    key.rsplit_once('#').is_some_and(|(_, exe)| exe == "msedgewebview2.exe")
}

/// Pure ancestor walker: given `(pid -> (parent_pid, exe_lower))` and Seda's own PID, returns the
/// lowercased ancestor `.exe` names of every non-Seda `msedgewebview2.exe` process.
/// New Microsoft Teams, RingCentral, Slack, and other WebView2 apps often capture audio inside
/// their child `msedgewebview2.exe`, which Windows logs under `NonPackaged\...#msedgewebview2.exe`.
fn webview_parent_exes_from_map(procs: &HashMap<u32, (u32, String)>, self_pid: u32) -> HashSet<String> {
    let mut parents = HashSet::new();
    for (&pid, (ppid, exe)) in procs {
        if exe != "msedgewebview2.exe" {
            continue;
        }
        let mut cur = *ppid;
        let mut chain = Vec::new();
        let mut owned_by_self = false;
        for _ in 0..5 {
            if cur == 0 || cur == pid {
                break;
            }
            if cur == self_pid {
                owned_by_self = true;
                break;
            }
            let Some((next_ppid, pexe)) = procs.get(&cur) else { break };
            if pexe == "seda.exe" {
                owned_by_self = true;
                break;
            }
            if pexe != "msedgewebview2.exe" {
                chain.push(pexe.clone());
            }
            if *next_ppid == cur {
                break;
            }
            cur = *next_ppid;
        }
        if !owned_by_self {
            parents.extend(chain);
        }
    }
    parents
}

/// Snapshot process parent relationships via ToolHelp32 to attribute `msedgewebview2.exe` mic use
/// to the real host call app (e.g. `ms-teams.exe`, `zoom.exe`, `ringcentral.exe`, `3cxdesktopapp.exe`).
fn webview_call_parents() -> HashSet<String> {
    let mut procs: HashMap<u32, (u32, String)> = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return HashSet::new();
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
    webview_parent_exes_from_map(&procs, std::process::id())
}

/// Test mode only: pretend this app (an id from APPS) is on a call.
pub static TEST_ACTIVE: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);

/// Call apps using the microphone right now (Seda itself never counts).
/// Verifies a live process to filter crashed-app ghosts, attributes WebView2 (`msedgewebview2.exe`)
/// audio sessions back to their host call app (such as New Microsoft Teams), and checks visible
/// browser window titles so voice search / AI voice tabs do not trigger false meeting popups while
/// keeping confirmed browser calls active across tab switches.
pub fn active() -> Vec<&'static CallApp> {
    let users: Vec<String> = mic_users()
        .into_iter()
        .filter(|(k, on)| *on && !is_self(k))
        .map(|(k, _)| k)
        .collect();
    let test = TEST_ACTIVE.lock().clone();
    let webview_mic = users.iter().any(|k| is_webview_key(k));
    let wv_parents = if webview_mic { webview_call_parents() } else { HashSet::new() };
    // Only enumerate live processes when an actual call-app key is active in ConsentStore, so
    // non-call mic apps (games, OBS, audio editors) incur zero process-enumeration overhead.
    let any_call_candidate = users.iter().any(|k| APPS.iter().any(|a| matches(a, k))) || !wv_parents.is_empty();
    let live = if any_call_candidate {
        running_processes()
    } else {
        if let Ok(mut cache) = LIVE_PROCS.lock() {
            *cache = None;
        }
        None
    };
    let mut browser_mic = false;
    let out: Vec<&'static CallApp> = APPS
        .iter()
        .filter(|a| {
            if test.as_deref() == Some(a.id) {
                return true;
            }
            let direct = users.iter().any(|k| matches(a, k) && is_alive(a, k, &live));
            let via_webview = !wv_parents.is_empty() && a.exes.iter().any(|exe| wv_parents.contains(*exe));
            if !direct && !via_webview {
                return false;
            }
            if a.id == "browser" && direct {
                browser_mic = true;
                if browser_window_in_call(a.exes) {
                    BROWSER_CALL_ACTIVE.store(true, Ordering::SeqCst);
                    return true;
                }
                return BROWSER_CALL_ACTIVE.load(Ordering::SeqCst);
            }
            true
        })
        .collect();
    if !browser_mic {
        BROWSER_CALL_ACTIVE.store(false, Ordering::SeqCst);
    }
    out
}

/// For "seda --calls": what Windows reports, to check detection on a PC.
pub fn report() -> String {
    let mut s = String::from("Call apps:\n");
    for a in apps() {
        s += &format!("  {:<28} {}\n", a.name, if a.installed { "installed" } else { "-" });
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
}
