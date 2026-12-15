//! Windows helpers: paste/copy via simulated keystrokes, foreground-app detection,
//! and showing a window without stealing focus.
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowTextW,
    GetWindowThreadProcessId, HWND_TOPMOST, IsIconic, IsWindowVisible, SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WS_BORDER, WS_CAPTION, WS_DLGFRAME, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_EX_WINDOWEDGE, WS_MAXIMIZEBOX, WS_MINIMIZE, WS_MINIMIZEBOX,
    WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};
use windows::core::PWSTR;

const VK_CONTROL: u16 = 0x11;
const VK_LSHIFT: u16 = 0xA0;
const VK_RSHIFT: u16 = 0xA1;
const VK_RCONTROL: u16 = 0xA3;
const VK_LMENU: u16 = 0xA4;
const VK_RMENU: u16 = 0xA5;
const VK_LWIN: u16 = 0x5B;
const VK_RWIN: u16 = 0x5C;

/// Bumped on every clipboard write Seda makes, so an older paste's delayed restore never overwrites
/// a newer paste or copy.
static CLIPBOARD_GEN: AtomicU64 = AtomicU64::new(0);
/// Pending original clipboard saved before an in-flight Seda paste, so back-to-back pastes inherit
/// the user's true original clipboard instead of overwriting it with the previous dictation.
static PENDING_CLIPBOARD: std::sync::LazyLock<parking_lot::Mutex<Option<(u64, SavedClipboard)>>> =
    std::sync::LazyLock::new(|| parking_lot::Mutex::new(None));

/// Navigation/system keys whose hardware scan codes carry the 0xE0 extended prefix. Without
/// `KEYEVENTF_EXTENDEDKEY`, `VK_LEFT` (scan 0x4B) is read by RDP and NumLock-sensitive apps as
/// Numpad 4 instead of Left Arrow.
fn is_extended_key(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 // PageUp, PageDown, End, Home, Left, Up, Right, Down
        | 0x2D | 0x2E // Insert, Delete
        | 0x5B | 0x5C | 0x5D // LWin, RWin, Apps
        | 0xA3 | 0xA5 // RCtrl, RAlt
    )
}

fn key(vk: u16, up: bool) -> INPUT {
    // Include the hardware scan code and extended flag: remote desktops, games, and some Electron
    // apps route by scan code and break when extended keys omit KEYEVENTF_EXTENDEDKEY.
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if is_extended_key(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: crate::hotkey::SEDA_MARK,
            },
        },
    }
}

fn send_keys(inputs: &[INPUT]) {
    if !inputs.is_empty() {
        unsafe {
            SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }
}

fn key_is_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

/// True when the focused window belongs to a program running as administrator. Windows blocks
/// a normal app from sending keystrokes to those, so pasting there cannot work.
pub fn foreground_is_elevated() -> bool {
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::OpenProcessToken;
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let proc_handle = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            Err(e) => {
                // ERROR_ACCESS_DENIED (5) on a real PID means an elevated/PPL/SYSTEM process.
                let denied = (e.code().0 as u32 & 0xFFFF) == 5;
                return denied && !self_is_elevated();
            }
        };
        let mut token = Default::default();
        let mut elevated = false;
        if OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token).is_ok() {
            let mut info = TOKEN_ELEVATION::default();
            let mut len = 0u32;
            if GetTokenInformation(token, TokenElevation, Some(&mut info as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok() {
                elevated = info.TokenIsElevated != 0;
            }
            let _ = CloseHandle(token);
        } else {
            // Can't even read its token: that is what an elevated process looks like from here.
            elevated = true;
        }
        let _ = CloseHandle(proc_handle);
        elevated && !self_is_elevated()
    }
}

fn self_is_elevated() -> bool {
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = Default::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut info = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(token, TokenElevation, Some(&mut info as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok();
        let _ = CloseHandle(token);
        ok && info.TokenIsElevated != 0
    }
}

/// Send Ctrl+<letter>, first releasing any conflicting modifiers that are currently held down.
/// `slow`: slightly wider pauses between key transitions so remote desktop sessions (RDP, Citrix,
/// VNC) don't drop or coalesce the chord.
fn ctrl_combo(letter: u16, slow: bool) {
    let gap = Duration::from_millis(if slow { 25 } else { 10 });
    // Release Shift / RCtrl first. Alt and Win are released AFTER VK_CONTROL is held down so
    // releasing bare Alt/Win never activates the app menu bar (SC_KEYMENU) or opens the Start Menu.
    let mut pre_release = Vec::new();
    for vk in [VK_LSHIFT, VK_RSHIFT, VK_RCONTROL] {
        if key_is_down(vk) {
            pre_release.push(key(vk, true));
        }
    }
    if !pre_release.is_empty() {
        send_keys(&pre_release);
        std::thread::sleep(gap);
    }
    send_keys(&[key(VK_CONTROL, false)]);
    let mut alt_win_release = Vec::new();
    for vk in [VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN] {
        if key_is_down(vk) {
            alt_win_release.push(key(vk, true));
        }
    }
    if !alt_win_release.is_empty() {
        send_keys(&alt_win_release);
    }
    std::thread::sleep(gap);
    send_keys(&[key(letter, false)]);
    std::thread::sleep(gap);
    send_keys(&[key(letter, true)]);
    std::thread::sleep(gap);
    send_keys(&[key(VK_CONTROL, true)]);
}

/// Retry an actual clipboard operation (OpenClipboard happens on get/set, not Clipboard::new()).
/// Office apps (Excel, Word, Outlook) and clipboard managers can hold the clipboard for 150-300 ms.
fn retry_clipboard<T>(mut op: impl FnMut(&mut arboard::Clipboard) -> Result<T, arboard::Error>) -> anyhow::Result<T> {
    let mut cb = arboard::Clipboard::new().map_err(|e| anyhow::anyhow!("clipboard init: {e}"))?;
    let mut last_err = None;
    for attempt in 0..12 {
        match op(&mut cb) {
            Ok(v) => return Ok(v),
            Err(arboard::Error::ClipboardOccupied) => {
                last_err = Some(arboard::Error::ClipboardOccupied);
                if attempt < 11 {
                    std::thread::sleep(Duration::from_millis(30));
                }
            }
            Err(e) => return Err(anyhow::anyhow!("clipboard: {e}")),
        }
    }
    Err(anyhow::anyhow!("clipboard busy: {:?}", last_err))
}

/// Put text on the clipboard without it landing in Windows clipboard history (Win+V) or the cloud
/// clipboard: what you dictate shouldn't be kept or synced anywhere.
fn set_private(cb: &mut arboard::Clipboard, text: &str) -> Result<(), arboard::Error> {
    use arboard::SetExtWindows;
    cb.set().exclude_from_history().exclude_from_cloud().text(text.to_string())
}

fn set_private_retry(text: &str) -> anyhow::Result<()> {
    retry_clipboard(|cb| set_private(cb, text))
}

/// The text already in the focused box, just before the caret. Empty when the app has no text
/// pattern (a game, a terminal, a canvas). This reads; it does not select or copy.
pub fn text_before_caret(max_chars: usize) -> String {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationTextPattern2, TextPatternRangeEndpoint_Start, TextUnit_Character, UIA_TextPattern2Id,
    };
    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize(); }
            }
        }
    }
    unsafe {
        // Pair every successful CoInitializeEx (S_OK or S_FALSE) with CoUninitialize so short-lived
        // dictation threads never leak COM apartment state.
        let _com = ComGuard(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
        let Ok(auto) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None::<&windows::core::IUnknown>, CLSCTX_INPROC_SERVER) else {
            return String::new();
        };
        let Ok(focused) = auto.GetFocusedElement() else { return String::new() };
        // Never read password inputs into LLM context.
        if focused.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(false) {
            return String::new();
        }
        let Ok(pattern) = focused.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) else {
            return String::new();
        };
        let mut active = windows::core::BOOL(0);
        let Ok(range) = pattern.GetCaretRange(&mut active) else { return String::new() };
        let back = max_chars.min(800) as i32;
        let _ = range.MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -back);
        // Pass -1 so CRLF/surrogate expansion never truncates the tail closest to the caret.
        let Ok(text) = range.GetText(-1) else { return String::new() };
        let owned = text.to_string();
        let count = owned.chars().count();
        if count <= max_chars {
            owned
        } else {
            owned.chars().skip(count - max_chars).collect()
        }
    }
}

pub fn paste(text: &str) -> anyhow::Result<()> {
    paste_for(text, is_remote_desktop_hwnd(foreground()))
}

enum SavedClipboard {
    Text(String),
    Image { width: usize, height: usize, bytes: Vec<u8> },
    Empty,
}

/// Cap saved clipboard bitmaps so a huge 4K/8K screenshot never pins tens of megabytes per paste.
const MAX_SAVED_IMAGE_BYTES: usize = 16 * 1024 * 1024;

fn save_clipboard(cb: &mut arboard::Clipboard) -> SavedClipboard {
    if let Ok(t) = cb.get_text() {
        return SavedClipboard::Text(t);
    }
    if let Ok(img) = cb.get_image() {
        if img.bytes.len() <= MAX_SAVED_IMAGE_BYTES {
            return SavedClipboard::Image { width: img.width, height: img.height, bytes: img.bytes.into_owned() };
        }
    }
    SavedClipboard::Empty
}

fn restore_clipboard(cb: &mut arboard::Clipboard, saved: SavedClipboard) {
    use arboard::SetExtWindows;
    match saved {
        SavedClipboard::Text(p) => {
            let _ = set_private(cb, &p);
        }
        SavedClipboard::Image { width, height, bytes } => {
            let _ = cb
                .set()
                .exclude_from_history()
                .exclude_from_cloud()
                .image(arboard::ImageData { width, height, bytes: std::borrow::Cow::Owned(bytes) });
        }
        SavedClipboard::Empty => {
            let _ = cb.clear();
        }
    }
}

fn is_browser_exe(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "chrome.exe"
            | "msedge.exe"
            | "firefox.exe"
            | "brave.exe"
            | "opera.exe"
            | "arc.exe"
            | "vivaldi.exe"
            | "zen.exe"
            | "waterfox.exe"
            | "librewolf.exe"
            | "floorp.exe"
    )
}

pub fn paste_for(text: &str, remote: bool) -> anyhow::Result<()> {
    paste_for_target(text, remote, None)
}

/// Paste `text` via private clipboard + Ctrl+V, re-verifying foreground window identity (and active
/// browser tab title for multi-tab browsers) immediately before `SendInput` after the clipboard
/// sync sleep so focus/tab switches during the sleep window never paste into the wrong target.
pub fn paste_for_target(text: &str, remote: bool, expected: Option<(isize, &str)>) -> anyhow::Result<()> {
    let check_target = || -> anyhow::Result<()> {
        if let Some((exp_hwnd, exp_title)) = expected {
            let cur = foreground();
            if cur != exp_hwnd {
                anyhow::bail!("You switched windows, so Seda didn't paste. The text is on your clipboard — press Ctrl+V.");
            }
            let (cur_exe, cur_title) = window_info(HWND(cur as _));
            if is_browser_exe(&cur_exe) && !exp_title.is_empty() && cur_title != exp_title {
                anyhow::bail!("The active browser tab changed, so Seda didn't paste. The text is on your clipboard — press Ctrl+V.");
            }
        }
        Ok(())
    };
    if let Err(e) = check_target() {
        let _ = copy_private(text);
        return Err(e);
    }
    if foreground_is_elevated() {
        CLIPBOARD_GEN.fetch_add(1, Ordering::SeqCst);
        *PENDING_CLIPBOARD.lock() = None;
        set_private_retry(text)?;
        anyhow::bail!("This window runs as administrator, so Windows blocks typing into it. The text is on your clipboard — press Ctrl+V.");
    }
    // If a prior paste hasn't restored the user's original clipboard yet, inherit that true original
    // instead of saving our own previous dictated text as the "original" clipboard.
    let previous = {
        let mut pending = PENDING_CLIPBOARD.lock();
        if let Some((_, saved)) = pending.take() {
            saved
        } else {
            retry_clipboard(|cb| Ok(save_clipboard(cb))).unwrap_or(SavedClipboard::Empty)
        }
    };
    let generation = CLIPBOARD_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    *PENDING_CLIPBOARD.lock() = Some((generation, previous));
    if let Err(e) = set_private_retry(text) {
        let mut pending = PENDING_CLIPBOARD.lock();
        if pending.as_ref().is_some_and(|(g, _)| *g == generation) {
            pending.take();
        }
        return Err(e);
    }
    // RDP syncs the host clipboard over a virtual channel (`rdpclip.exe`), which takes ~150-300 ms
    // rather than ~50 ms locally. Give it enough time so Ctrl+V reads our new text once.
    std::thread::sleep(Duration::from_millis(if remote { 220 } else { 70 }));
    // Re-verify target window/tab and elevation RIGHT BEFORE SendInput to close the sleep TOCTOU.
    if foreground_is_elevated() {
        anyhow::bail!("This window runs as administrator, so Windows blocks typing into it. The text is on your clipboard — press Ctrl+V.");
    }
    if let Err(e) = check_target() {
        // Keep the dictated text on the clipboard (cancel auto-restore) so the user can Ctrl+V manually.
        CLIPBOARD_GEN.fetch_add(1, Ordering::SeqCst);
        *PENDING_CLIPBOARD.lock() = None;
        return Err(e);
    }
    ctrl_combo(0x56, remote); // V
    let ours = text.to_string();
    let restore_ms = if remote { 2500 } else { 1500 };
    std::thread::spawn(move || {
        let mut slept = 0u64;
        while slept < restore_ms {
            let step = (restore_ms - slept).min(150);
            std::thread::sleep(Duration::from_millis(step));
            slept += step;
            if CLIPBOARD_GEN.load(Ordering::SeqCst) != generation {
                return;
            }
        }
        let saved = {
            let mut pending = PENDING_CLIPBOARD.lock();
            if pending.as_ref().is_some_and(|(g, _)| *g == generation) {
                pending.take().map(|(_, s)| s)
            } else {
                None
            }
        };
        let Some(previous) = saved else { return };
        let current = retry_clipboard(|cb| cb.get_text()).ok();
        if current.as_deref() == Some(ours.as_str()) {
            let mut slot = Some(previous);
            let _ = retry_clipboard(|cb| {
                if let Some(s) = slot.take() {
                    restore_clipboard(cb, s);
                }
                Ok(())
            });
        }
    });
    Ok(())
}

/// Copy the current selection of the focused app. Returns None if nothing is selected.
pub fn copy_selection() -> Option<String> {
    let remote = is_remote_desktop_hwnd(foreground());
    let previous = {
        let mut pending = PENDING_CLIPBOARD.lock();
        if let Some((_, saved)) = pending.take() {
            saved
        } else {
            retry_clipboard(|cb| Ok(save_clipboard(cb))).unwrap_or(SavedClipboard::Empty)
        }
    };
    let marker = "\u{2063}seda-empty\u{2063}";
    CLIPBOARD_GEN.fetch_add(1, Ordering::SeqCst);
    set_private_retry(marker).ok()?;
    if remote {
        std::thread::sleep(Duration::from_millis(120));
    }
    ctrl_combo(0x43, remote); // C
    let t = Instant::now();
    let mut got = None;
    let wait = Duration::from_millis(if remote { 1000 } else { 600 });
    let mut cb = arboard::Clipboard::new().ok()?;
    while t.elapsed() < wait {
        std::thread::sleep(Duration::from_millis(30));
        if let Ok(s) = cb.get_text() {
            if s != marker {
                got = Some(s);
                break;
            }
        }
    }
    let mut slot = Some(previous);
    let _ = retry_clipboard(|c| {
        if let Some(s) = slot.take() {
            restore_clipboard(c, s);
        }
        Ok(())
    });
    got.filter(|s| !s.trim().is_empty())
}

/// Put text on the clipboard (kept out of clipboard history) without pasting it.
pub fn copy_private(text: &str) -> anyhow::Result<()> {
    CLIPBOARD_GEN.fetch_add(1, Ordering::SeqCst);
    *PENDING_CLIPBOARD.lock() = None;
    set_private_retry(text)
}

fn window_class(hwnd: isize) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(HWND(hwnd as _), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// A console or terminal emulator window (cmd, PowerShell, Windows Terminal, Alacritty, WezTerm,
/// PuTTY, WSL/SSH clients, etc.), where embedded newlines execute commands immediately.
pub fn is_console(hwnd: isize) -> bool {
    let class = window_class(hwnd);
    if matches!(
        class.as_str(),
        "ConsoleWindowClass" | "CASCADIA_HOSTING_WINDOW_CLASS" | "PseudoConsoleWindow" | "mintty" | "PuTTY" | "VirtualConsoleClass"
    ) {
        return true;
    }
    let (exe, _) = window_info(HWND(hwnd as _));
    matches!(
        exe.as_str(),
        "windowsterminal.exe"
            | "wt.exe"
            | "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "alacritty.exe"
            | "wezterm-gui.exe"
            | "wezterm.exe"
            | "hyper.exe"
            | "tabby.exe"
            | "kitty.exe"
            | "rio.exe"
            | "warp.exe"
            | "putty.exe"
            | "termius.exe"
            | "conemu64.exe"
            | "conemu.exe"
            | "cmder.exe"
            | "mobaxterm.exe"
            | "xshell.exe"
            | "securecrt.exe"
            | "mintty.exe"
    )
}

/// Pure classifier for remote desktop / VM sessions, where UIA cannot read the caret, clipboard
/// sync is asynchronous, and Shift+Left in-place replacement can double-paste.
pub fn is_remote_desktop_match(exe: &str, title: &str, class: &str) -> bool {
    let exe = exe.to_lowercase();
    if matches!(
        exe.as_str(),
        "mstsc.exe"
            | "msrdc.exe"
            | "msrdcw.exe"
            | "windowsapp.exe"
            | "wfica32.exe"
            | "cdviewer.exe"
            | "vmware-view.exe"
            | "vmware.exe"
            | "vmplayer.exe"
            | "vmware-vmx.exe"
            | "virtualboxvm.exe"
            | "parsecd.exe"
            | "anydesk.exe"
            | "rustdesk.exe"
            | "teamviewer.exe"
            | "vncviewer.exe"
            | "tvnviewer.exe"
            | "realvnc.exe"
            | "remotedesktopmanager.exe"
            | "mremoteng.exe"
            | "royalts.exe"
            | "moonlight.exe"
    ) {
        return true;
    }
    if matches!(
        class,
        "TscShellContainerClass"
            | "TSSHELLWND"
            | "RAIL_WINDOW"
            | "OPContainerClass"
            | "IHWindowClass"
            | "CtxICADisp"
            | "VMPlayerFrame"
            | "VMUIFrame"
    ) {
        return true;
    }
    let t = title.to_lowercase();
    t.contains("remote desktop") || t.contains("chrome remote desktop")
}

pub fn is_remote_desktop(exe: &str, title: &str, hwnd: isize) -> bool {
    let class = if hwnd != 0 { window_class(hwnd) } else { String::new() };
    is_remote_desktop_match(exe, title, &class)
}

pub fn is_remote_desktop_hwnd(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let class = window_class(hwnd);
    let (exe, title) = window_info(HWND(hwnd as _));
    is_remote_desktop_match(&exe, &title, &class)
}

/// True for spreadsheets (Microsoft Excel, LibreOffice Calc, Google Sheets, Excel for the Web),
/// where trailing spaces pollute cells and newlines split across rows below.
pub fn is_spreadsheet(exe: &str, title: &str) -> bool {
    let exe = exe.to_lowercase();
    if matches!(exe.as_str(), "excel.exe" | "scalc.exe") {
        return true;
    }
    let t = title.to_lowercase();
    t.contains("google sheets")
        || t.contains("microsoft excel")
        || t.ends_with(" - excel")
        || t.contains(" - excel - ")
        || t.contains(".xlsx")
        || t.contains(".xls")
}

pub fn foreground() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

pub fn focus(hwnd: isize) {
    unsafe {
        let _ = SetForegroundWindow(HWND(hwnd as _));
    }
}

/// (exe name in lowercase, window title) of `hwnd`.
fn window_info(hwnd: HWND) -> (String, String) {
    unsafe {
        let mut title = [0u16; 512];
        let n = GetWindowTextW(hwnd, &mut title);
        let title = String::from_utf16_lossy(&title[..n.max(0) as usize]);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let mut exe = String::new();
        if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut buf = [0u16; 1024];
            let mut size = buf.len() as u32;
            if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size).is_ok() {
                let path = String::from_utf16_lossy(&buf[..size as usize]);
                exe = path.rsplit('\\').next().unwrap_or_default().to_lowercase();
            }
            let _ = CloseHandle(h);
        }
        (exe, title)
    }
}

/// (exe name in lowercase, window title) of the focused window.
pub fn foreground_app() -> (String, String) {
    window_info(unsafe { GetForegroundWindow() })
}

/// Pick a writing style from the focused app.
pub fn style_for(exe: &str, title: &str) -> &'static str {
    let t = title.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if matches!(exe, "outlook.exe" | "olk.exe" | "thunderbird.exe" | "hxoutlook.exe")
        || has(&["gmail", "outlook", "inbox", "- mail", "compose", "proton mail", "yahoo mail", "icloud mail", "fastmail", "zoho mail", "webmail"])
    {
        crate::llm::STYLE_EMAIL
    } else if has(&["jira", "linear", "asana", "trello", "clickup", "github", "gitlab", "azure devops", "monday.com", "notion"]) {
        crate::llm::STYLE_TICKET
    } else if matches!(exe, "ms-teams.exe" | "teams.exe" | "slack.exe" | "whatsapp.exe" | "telegram.exe" | "discord.exe" | "signal.exe")
        || has(&["whatsapp", "telegram", "slack", "microsoft teams", "discord", "messenger"])
    {
        crate::llm::STYLE_CHAT
    } else {
        ""
    }
}

pub fn friendly_app_name(exe: &str, title: &str) -> String {
    let base = exe.trim_end_matches(".exe");
    let name = match base {
        "olk" | "outlook" | "hxoutlook" => "Outlook",
        "ms-teams" | "teams" => "Teams",
        "chrome" => "Chrome",
        "msedge" => "Edge",
        "firefox" => "Firefox",
        "winword" => "Word",
        "excel" => "Excel",
        "powerpnt" => "PowerPoint",
        "onenote" => "OneNote",
        "code" => "VS Code",
        "slack" => "Slack",
        "whatsapp" => "WhatsApp",
        "telegram" => "Telegram",
        "notepad" => "Notepad",
        "" => "",
        other => other,
    };
    // For browsers, the site in the title is more useful than the browser name.
    if matches!(base, "chrome" | "msedge" | "firefox" | "brave" | "arc") {
        if let Some(site) = title.rsplit(" - ").nth(1) {
            return site.chars().take(28).collect();
        }
    }
    name.to_string()
}

/// Frameless, never takes focus, always on top, not in Alt+Tab. `click_through`: clicks pass to the window below.
pub fn make_overlay(hwnd: isize, click_through: bool) {
    unsafe {
        let h = HWND(hwnd as _);
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        let strip = (WS_CAPTION.0
            | WS_THICKFRAME.0
            | WS_SYSMENU.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0
            | WS_BORDER.0
            | WS_DLGFRAME.0
            | WS_MINIMIZE.0) as isize;
        SetWindowLongPtrW(h, GWL_STYLE, (style & !strip) | WS_POPUP.0 as isize);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        // Drop TRANSPARENT too, or turning click-through off would leave the old flag in place
        // and the circle could never receive a click.
        let drop = (WS_EX_WINDOWEDGE.0 | WS_EX_CLIENTEDGE.0 | WS_EX_DLGMODALFRAME.0 | WS_EX_TRANSPARENT.0) as isize;
        let mut flags = (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) as isize;
        if click_through {
            flags |= WS_EX_TRANSPARENT.0 as isize;
        }
        SetWindowLongPtrW(h, GWL_EXSTYLE, (ex & !drop) | flags);
        let _ = SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Physical-pixel geometry of a Windows monitor from `GetMonitorInfoW`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorBounds {
    pub monitor_left: i32,
    pub monitor_top: i32,
    pub monitor_right: i32,
    pub monitor_bottom: i32,
    pub work_left: i32,
    pub work_top: i32,
    pub work_right: i32,
    pub work_bottom: i32,
}

impl MonitorBounds {
    pub fn monitor_width(&self) -> i32 {
        (self.monitor_right - self.monitor_left).max(1)
    }
    pub fn monitor_height(&self) -> i32 {
        (self.monitor_bottom - self.monitor_top).max(1)
    }
    pub fn work_width(&self) -> i32 {
        (self.work_right - self.work_left).max(1)
    }
    pub fn work_height(&self) -> i32 {
        (self.work_bottom - self.work_top).max(1)
    }
}

fn is_shell_window_class(class: &str) -> bool {
    matches!(
        class,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "Windows.UI.Core.CoreWindow"
            | "ForegroundStaging"
    )
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    let mut cloaked: u32 = 0;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

fn monitor_bounds_from_handle(hmon: windows::Win32::Graphics::Gdi::HMONITOR) -> Option<MonitorBounds> {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
    if hmon.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let ok = unsafe { GetMonitorInfoW(hmon, &mut info).as_bool() };
    if !ok || info.rcMonitor.right <= info.rcMonitor.left || info.rcMonitor.bottom <= info.rcMonitor.top {
        return None;
    }
    Some(MonitorBounds {
        monitor_left: info.rcMonitor.left,
        monitor_top: info.rcMonitor.top,
        monitor_right: info.rcMonitor.right,
        monitor_bottom: info.rcMonitor.bottom,
        work_left: info.rcWork.left,
        work_top: info.rcWork.top,
        work_right: info.rcWork.right,
        work_bottom: info.rcWork.bottom,
    })
}

/// Target monitor for overlays (pill / call card) in exact physical screen coordinates:
/// 1. Monitor owning the active foreground window (via Win32 `MonitorFromWindow`, which handles
///    negative multi-monitor coordinates, maximized borders, and mixed DPI accurately) — unless
///    the foreground window is null, minimized, invisible, cloaked, desktop/taskbar, or `exclude_hwnd`.
/// 2. Monitor under the mouse cursor (`GetCursorPos` + `MonitorFromPoint`).
/// 3. Primary monitor fallback.
pub fn target_monitor_bounds(exclude_hwnd: isize) -> Option<MonitorBounds> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint, MonitorFromWindow,
    };
    unsafe {
        let fg = GetForegroundWindow();
        let usable_fg = !fg.0.is_null()
            && (fg.0 as isize) != exclude_hwnd
            && IsWindowVisible(fg).as_bool()
            && !IsIconic(fg).as_bool()
            && !is_window_cloaked(fg)
            && !is_shell_window_class(&window_class(fg.0 as isize));
        if usable_fg {
            let hmon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
            if let Some(b) = monitor_bounds_from_handle(hmon) {
                return Some(b);
            }
        }
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            if let Some(b) = monitor_bounds_from_handle(hmon) {
                return Some(b);
            }
        }
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        monitor_bounds_from_handle(hmon)
    }
}

/// Clamp `(x, y)` so a window of size `(w, h)` stays completely inside `[left..right, top..bottom]`.
pub fn clamp_to_rect(x: i32, y: i32, w: i32, h: i32, left: i32, top: i32, right: i32, bottom: i32) -> (i32, i32) {
    let max_x = (right - w).max(left);
    let max_y = (bottom - h).max(top);
    (x.clamp(left, max_x), y.clamp(top, max_y))
}

/// Atomically position, size, and show an overlay as `HWND_TOPMOST` without stealing focus.
/// Clears any minimized style and re-applies `SetWindowPos` once if a mixed-DPI jump shifted the rect.
pub fn place_topmost_overlay(hwnd: isize, x: i32, y: i32, width: i32, height: i32) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    unsafe {
        let h = HWND(hwnd as _);
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        if (style & WS_MINIMIZE.0 as isize) != 0 {
            SetWindowLongPtrW(h, GWL_STYLE, style & !(WS_MINIMIZE.0 as isize));
        }
        let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), x, y, width, height, flags);
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        // When crossing monitors with different DPI scaling, Windows may send WM_DPICHANGED during
        // the first move and adjust the rect. Verify and re-apply once so coordinates are exact.
        let mut r = RECT::default();
        if GetWindowRect(h, &mut r).is_ok()
            && (r.left != x || r.top != y || (r.right - r.left) != width || (r.bottom - r.top) != height)
        {
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), x, y, width, height, flags);
        }
    }
}

/// Re-assert `HWND_TOPMOST` and visibility without moving, resizing, or stealing focus.
pub fn raise_topmost(hwnd: isize) {
    unsafe {
        let h = HWND(hwnd as _);
        let _ = SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

/// Clip the pill window to the Seda icon's rounded square, or restore the full rectangle.
/// The corner radius matches `seda-icon.svg` (229.9 on a 1024 canvas), so the corners outside
/// the icon are not part of the window and the desktop shows through.
/// The region is applied only after the window has a real size: an empty clip hides a WebView.
pub fn clip_icon(hwnd: isize, on: bool, px: i32, py: i32) {
    use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, SetWindowRgn};
    unsafe {
        let h = HWND(hwnd as _);
        if !on || px < 8 || py < 8 {
            let _ = SetWindowRgn(h, None, true);
            return;
        }
        let radius = ((px.min(py) as f64) * (229.9 / 1024.0)).round() as i32;
        let curve = (radius * 2).max(2);
        let rgn = CreateRoundRectRgn(0, 0, px, py, curve, curve);
        if rgn.is_invalid() {
            return;
        }
        // Success: Windows now owns the region and deletes it. On failure we must delete it ourselves.
        if SetWindowRgn(h, Some(rgn), true) == 0 {
            use windows::core::Free;
            let mut rgn = rgn;
            rgn.free();
        }
    }
}

/// Native rounded corners (Windows 11) for the status capsule. The desktop icon turns them off:
/// that preference draws a light frame. The icon's own anti-aliased corners are the shape.
pub fn round_corners(hwnd: isize, round: bool) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    unsafe {
        let pref = if round { DWMWCP_ROUND } else { DWMWCP_DONOTROUND };
        let _ = DwmSetWindowAttribute(
            HWND(hwnd as _),
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&pref) as u32,
        );
        // No 1px light window border around the pill (DWMWA_COLOR_NONE).
        let none: u32 = 0xFFFF_FFFE;
        let _ = DwmSetWindowAttribute(HWND(hwnd as _), DWMWA_BORDER_COLOR, &none as *const _ as *const std::ffi::c_void, 4);
    }
}

/// The idle icon's clear corners turn white while Windows paints this window in dark mode.
/// The mark is already dark, so the frame stays light and the desktop shows through.
pub fn clear_dark_corners(hwnd: isize) {
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    unsafe {
        // A Windows BOOL is 4 bytes. This crate no longer exports that type.
        let light: i32 = 0;
        let _ = DwmSetWindowAttribute(
            HWND(hwnd as _),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &light as *const i32 as *const std::ffi::c_void,
            4,
        );
    }
}

pub fn show_no_activate(hwnd: isize) {
    unsafe {
        let h = HWND(hwnd as _);
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

pub fn hide(hwnd: isize) {
    unsafe {
        let _ = ShowWindow(HWND(hwnd as _), SW_HIDE);
    }
}

/// First byte of `Explorer\StartupApproved\Run\<name>`: even (0x02, 0x06) = enabled, odd (0x03, 0x05, 0x07) = disabled by user in Task Manager / Windows Settings.
pub fn startup_approved_disabled(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(|&b| (b & 1) == 1)
}

/// True when Windows Task Manager / Startup Apps has explicitly disabled Seda's HKCU\Run entry.
pub fn is_autostart_blocked_by_windows() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_BINARY, RegCloseKey, RegGetValueW, RegOpenKeyExW};
    use windows::core::PCWSTR;
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run\0".encode_utf16().collect();
    let name: Vec<u16> = "Seda\0".encode_utf16().collect();
    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), Some(0), KEY_READ, &mut hkey).is_err() {
            return false;
        }
        let mut buf = [0u8; 16];
        let mut len = buf.len() as u32;
        let ok = RegGetValueW(
            hkey,
            PCWSTR::null(),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        ok && len > 0 && startup_approved_disabled(&buf[..len as usize])
    }
}

/// Directly write or remove `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Seda` pointing to
/// `"{exe}" --hidden`, and clear any disabled flag in `Explorer\StartupApproved\Run\Seda` when enabling
/// so Windows actually launches Seda after a restart.
pub fn sync_windows_autostart(exe: &std::path::Path, enable: bool) -> Result<(), String> {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_SET_VALUE, REG_BINARY, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW,
        RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::PCWSTR;
    let run_subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0".encode_utf16().collect();
    let approved_subkey: Vec<u16> =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run\0".encode_utf16().collect();
    let name: Vec<u16> = "Seda\0".encode_utf16().collect();

    unsafe {
        if enable {
            let mut hkey = Default::default();
            RegCreateKeyExW(HKEY_CURRENT_USER, PCWSTR(run_subkey.as_ptr()), Some(0), PCWSTR::null(), Default::default(), KEY_SET_VALUE, None, &mut hkey, None)
                .ok()
                .map_err(|e| format!("open Run key: {e}"))?;
            let cmd = format!("\"{}\" --hidden\0", exe.display());
            let wide: Vec<u16> = cmd.encode_utf16().collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let res = RegSetValueExW(hkey, PCWSTR(name.as_ptr()), Some(0), REG_SZ, Some(bytes))
                .ok()
                .map_err(|e| format!("write Run value: {e}"));
            let _ = RegCloseKey(hkey);
            res?;

            // Clear any Task Manager disabled state in StartupApproved\Run so Windows honors the Run entry.
            let mut ahkey = Default::default();
            if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(approved_subkey.as_ptr()), Some(0), KEY_SET_VALUE, &mut ahkey).is_ok() {
                let enabled_flag: [u8; 12] = [0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
                let _ = RegSetValueExW(ahkey, PCWSTR(name.as_ptr()), Some(0), REG_BINARY, Some(&enabled_flag));
                let _ = RegCloseKey(ahkey);
            }
            Ok(())
        } else {
            let mut hkey = Default::default();
            if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(run_subkey.as_ptr()), Some(0), KEY_SET_VALUE, &mut hkey).is_ok() {
                let _ = RegDeleteValueW(hkey, PCWSTR(name.as_ptr()));
                let _ = RegCloseKey(hkey);
            }
            Ok(())
        }
    }
}

/// Map a WinRT `StartupTaskState` to a simple UI string.
fn startup_task_state_str(state: windows::ApplicationModel::StartupTaskState) -> &'static str {
    use windows::ApplicationModel::StartupTaskState;
    match state {
        StartupTaskState::Enabled | StartupTaskState::EnabledByPolicy => "enabled",
        StartupTaskState::Disabled => "disabled",
        StartupTaskState::DisabledByUser | StartupTaskState::DisabledByPolicy => "disabled_by_user",
        _ => "unavailable",
    }
}

/// Live state of the MSIX `SedaStartup` task via the official WinRT StartupTask API.
/// Returns `"enabled"`, `"disabled"`, `"disabled_by_user"`, or `"unavailable"` (non-MSIX).
pub fn store_startup_state() -> String {
    use windows::ApplicationModel::StartupTask;
    use windows::core::HSTRING;
    let Ok(op) = StartupTask::GetAsync(&HSTRING::from("SedaStartup")) else {
        return "unavailable".into();
    };
    let Ok(task) = op.get() else {
        return "unavailable".into();
    };
    let Ok(state) = task.State() else {
        return "unavailable".into();
    };
    startup_task_state_str(state).into()
}

/// Enable or disable the MSIX `SedaStartup` task directly in-app via WinRT `StartupTask`.
pub fn set_store_startup(enable: bool) -> Result<String, String> {
    use windows::ApplicationModel::StartupTask;
    use windows::core::HSTRING;
    let task = StartupTask::GetAsync(&HSTRING::from("SedaStartup"))
        .map_err(|e| format!("Startup task unavailable: {e}"))?
        .get()
        .map_err(|e| format!("Could not query Windows startup task: {e}"))?;
    if enable {
        let state = task
            .RequestEnableAsync()
            .map_err(|e| format!("Could not request Windows startup: {e}"))?
            .get()
            .map_err(|e| format!("Windows startup request failed: {e}"))?;
        Ok(startup_task_state_str(state).into())
    } else {
        task.Disable().map_err(|e| format!("Could not disable Windows startup: {e}"))?;
        let state = task.State().map_err(|e| format!("Could not read Windows startup state: {e}"))?;
        Ok(startup_task_state_str(state).into())
    }
}

/// True when this MSIX process was launched automatically on Windows login by `windows.startupTask`,
/// which cannot pass CLI flags like `--hidden`. Lets Store builds start quietly in the tray.
pub fn launched_by_startup_task() -> bool {
    use windows::ApplicationModel::Activation::ActivationKind;
    use windows::ApplicationModel::AppInstance;
    let Ok(args) = AppInstance::GetActivatedEventArgs() else {
        return false;
    };
    matches!(args.Kind(), Ok(ActivationKind::StartupTask))
}

/// All processes listening on loopback/wildcard:`port` across BOTH IPv4 (`127.0.0.1`, `0.0.0.0`)
/// and IPv6 (`::1`, `::`). Seda only talks to its writing AI when the sole listener on `port` is
/// the exact child process it started.
pub fn tcp_listener_pids(port: u16) -> Vec<u32> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};
    let mut pids = Vec::new();
    let loopback_v4 = u32::from_ne_bytes([127, 0, 0, 1]);
    let loopback_v6: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    let any_v6: [u8; 16] = [0; 16];
    unsafe {
        // IPv4 listeners
        let mut size = 0u32;
        let _ = GetExtendedTcpTable(None, &mut size, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_LISTENER, 0);
        for _ in 0..3 {
            let words = (size as usize + 1024).div_ceil(std::mem::size_of::<u32>()).max(64);
            let mut buf = vec![0u32; words];
            let mut buf_bytes = (buf.len() * std::mem::size_of::<u32>()) as u32;
            let rc = GetExtendedTcpTable(Some(buf.as_mut_ptr() as *mut _), &mut buf_bytes, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_LISTENER, 0);
            if rc == 122 {
                size = buf_bytes;
                continue;
            }
            if rc != 0 {
                break;
            }
            let base = buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID;
            let header_bytes = std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
            if (buf_bytes as usize) < header_bytes {
                break;
            }
            let count = std::ptr::addr_of!((*base).dwNumEntries).read_unaligned() as usize;
            let Some(needed) = count
                .checked_mul(std::mem::size_of::<MIB_TCPROW_OWNER_PID>())
                .and_then(|n| n.checked_add(header_bytes))
            else {
                break;
            };
            if needed > buf_bytes as usize {
                break;
            }
            let rows_ptr = std::ptr::addr_of!((*base).table) as *const MIB_TCPROW_OWNER_PID;
            let rows = std::slice::from_raw_parts(rows_ptr, count);
            for r in rows {
                if u16::from_be((r.dwLocalPort & 0xFFFF) as u16) == port
                    && (r.dwLocalAddr == loopback_v4 || r.dwLocalAddr == 0)
                {
                    pids.push(r.dwOwningPid);
                }
            }
            break;
        }
        // IPv6 listeners (detect dual-stack or ::1/:: squatters on the same port)
        let mut size6 = 0u32;
        let _ = GetExtendedTcpTable(None, &mut size6, false, AF_INET6.0 as u32, TCP_TABLE_OWNER_PID_LISTENER, 0);
        for _ in 0..3 {
            let words = (size6 as usize + 1024).div_ceil(std::mem::size_of::<u32>()).max(64);
            let mut buf = vec![0u32; words];
            let mut buf_bytes = (buf.len() * std::mem::size_of::<u32>()) as u32;
            let rc = GetExtendedTcpTable(Some(buf.as_mut_ptr() as *mut _), &mut buf_bytes, false, AF_INET6.0 as u32, TCP_TABLE_OWNER_PID_LISTENER, 0);
            if rc == 122 {
                size6 = buf_bytes;
                continue;
            }
            if rc != 0 {
                break;
            }
            let base = buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID;
            let header_bytes = std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
            if (buf_bytes as usize) < header_bytes {
                break;
            }
            let count = std::ptr::addr_of!((*base).dwNumEntries).read_unaligned() as usize;
            let Some(needed) = count
                .checked_mul(std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>())
                .and_then(|n| n.checked_add(header_bytes))
            else {
                break;
            };
            if needed > buf_bytes as usize {
                break;
            }
            let rows_ptr = std::ptr::addr_of!((*base).table) as *const MIB_TCP6ROW_OWNER_PID;
            let rows = std::slice::from_raw_parts(rows_ptr, count);
            for r in rows {
                if u16::from_be((r.dwLocalPort & 0xFFFF) as u16) == port
                    && (r.ucLocalAddr == loopback_v6 || r.ucLocalAddr == any_v6)
                {
                    pids.push(r.dwOwningPid);
                }
            }
            break;
        }
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_keys_include_arrows_and_nav() {
        assert!(is_extended_key(0x25)); // VK_LEFT
        assert!(is_extended_key(0x27)); // VK_RIGHT
        assert!(is_extended_key(0x2E)); // VK_DELETE
        assert!(is_extended_key(VK_RCONTROL));
        assert!(!is_extended_key(0x56)); // V
        assert!(!is_extended_key(0x10)); // VK_SHIFT
        assert!(!is_extended_key(VK_CONTROL));
    }

    #[test]
    fn remote_desktop_detection() {
        assert!(is_remote_desktop_match("mstsc.exe", "10.0.0.5 - Remote Desktop Connection", ""));
        assert!(is_remote_desktop_match("MSRDC.EXE", "Work PC", ""));
        assert!(is_remote_desktop_match("unknown.exe", "Server", "TscShellContainerClass"));
        assert!(is_remote_desktop_match("chrome.exe", "Office PC - Chrome Remote Desktop - Google Chrome", "Chrome_WidgetWin_1"));
        assert!(!is_remote_desktop_match("chrome.exe", "Gmail - Google Chrome", "Chrome_WidgetWin_1"));
        assert!(!is_remote_desktop_match("code.exe", "lib.rs - Visual Studio Code", "Chrome_WidgetWin_1"));
    }

    #[test]
    fn clamp_keeps_overlay_inside_negative_and_positive_monitors() {
        // Left monitor with negative X coordinates (-1920..0, 0..1040).
        assert_eq!(clamp_to_rect(-2100, 1200, 184, 36, -1920, 0, 0, 1040), (-1920, 1004));
        assert_eq!(clamp_to_rect(-1052, 976, 184, 36, -1920, 0, 0, 1040), (-1052, 976));
        assert_eq!(clamp_to_rect(50, -30, 184, 36, -1920, 0, 0, 1040), (-184, 0));
        // Primary monitor (0..2560, 0..1400).
        assert_eq!(clamp_to_rect(3000, 1500, 430, 36, 0, 0, 2560, 1400), (2130, 1364));
    }

    #[test]
    fn shell_window_classes_fall_back_to_cursor_monitor() {
        assert!(is_shell_window_class("Progman"));
        assert!(is_shell_window_class("WorkerW"));
        assert!(is_shell_window_class("Shell_TrayWnd"));
        assert!(is_shell_window_class("Shell_SecondaryTrayWnd"));
        assert!(!is_shell_window_class("Chrome_WidgetWin_1"));
        assert!(!is_shell_window_class("Notepad"));
    }

    #[test]
    fn startup_approved_flag_detection() {
        assert!(!startup_approved_disabled(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!startup_approved_disabled(&[0x06, 0, 0, 0]));
        assert!(startup_approved_disabled(&[0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(startup_approved_disabled(&[0x07, 0, 0, 0]));
        assert!(!startup_approved_disabled(&[]));
    }

    #[test]
    fn spreadsheet_and_office_detection() {
        assert!(is_spreadsheet("EXCEL.EXE", "Budget.xlsx - Excel"));
        assert!(is_spreadsheet("scalc.exe", "Sheet1 - LibreOffice Calc"));
        assert!(is_spreadsheet("chrome.exe", "Q4 Forecast - Google Sheets - Google Chrome"));
        assert!(is_spreadsheet("msedge.exe", "Invoices.xlsx - Microsoft Excel - Edge"));
        assert!(!is_spreadsheet("winword.exe", "Proposal.docx - Word"));
        assert!(!is_spreadsheet("chrome.exe", "How to excel at interviews - Google Chrome"));
        assert_eq!(friendly_app_name("excel.exe", "Book1 - Excel"), "Excel");
        assert_eq!(friendly_app_name("winword.exe", "Doc1 - Word"), "Word");
        assert_eq!(friendly_app_name("powerpnt.exe", "Deck - PowerPoint"), "PowerPoint");
        assert_eq!(style_for("outlook.exe", "Inbox - Outlook"), crate::llm::STYLE_EMAIL);
        assert_eq!(style_for("chrome.exe", "Compose - Yahoo Mail - Google Chrome"), crate::llm::STYLE_EMAIL);
    }
}