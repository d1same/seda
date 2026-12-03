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
    GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetForegroundWindow, GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId,
    SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WS_BORDER, WS_CAPTION, WS_DLGFRAME,
    WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    WS_EX_WINDOWEDGE, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};
use windows::core::PWSTR;

const VK_SHIFT: u16 = 0x10;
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
        let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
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
    let mut release = Vec::new();
    for vk in [VK_LSHIFT, VK_RSHIFT, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN, VK_RCONTROL] {
        if key_is_down(vk) {
            release.push(key(vk, true));
        }
    }
    if !release.is_empty() {
        send_keys(&release);
        std::thread::sleep(Duration::from_millis(if slow { 25 } else { 10 }));
    }
    let gap = Duration::from_millis(if slow { 25 } else { 10 });
    send_keys(&[key(VK_CONTROL, false)]);
    std::thread::sleep(gap);
    send_keys(&[key(letter, false)]);
    std::thread::sleep(gap);
    send_keys(&[key(letter, true)]);
    std::thread::sleep(gap);
    send_keys(&[key(VK_CONTROL, true)]);
}

/// Paste `text` at the cursor of the focused app.
///
/// The previous clipboard comes back only after a delay, and only if the clipboard still holds our
/// text and no newer Seda paste/copy ran: browsers, Electron apps (Teams, Slack, Discord…) and RDP
/// sessions read the clipboard asynchronously after Ctrl+V, and restoring sooner made them paste
/// the OLD clipboard instead.
/// Put text on the clipboard without it landing in Windows clipboard history (Win+V) or the cloud
/// clipboard: what you dictate shouldn't be kept or synced anywhere.
fn set_private(cb: &mut arboard::Clipboard, text: &str) -> Result<(), arboard::Error> {
    use arboard::SetExtWindows;
    cb.set().exclude_from_history().exclude_from_cloud().text(text.to_string())
}

const VK_LEFT: u16 = 0x25;

fn open_clipboard() -> anyhow::Result<arboard::Clipboard> {
    let mut last_err = None;
    for attempt in 0..5 {
        match arboard::Clipboard::new() {
            Ok(cb) => return Ok(cb),
            Err(e) => {
                last_err = Some(e);
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
    Err(anyhow::anyhow!("clipboard busy: {:?}", last_err))
}

/// True if `s` contains right-to-left (Arabic, Persian, Hebrew, Urdu) characters, where Shift+Left
/// moves visually left rather than logically back and can corrupt text in-place.
pub fn contains_rtl(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c,
            '\u{0590}'..='\u{06FF}'
                | '\u{0750}'..='\u{077F}'
                | '\u{08A0}'..='\u{08FF}'
                | '\u{FB50}'..='\u{FDFF}'
                | '\u{FE70}'..='\u{FEFF}'
        )
    })
}

/// Select the draft just before the caret, then paste `new` over it.
/// The caret has to still be at the end of the draft this just typed.
pub fn replace_tail(old: &str, new: &str) -> anyhow::Result<()> {
    use unicode_segmentation::UnicodeSegmentation;
    let hwnd = foreground();
    if is_console(hwnd) || is_remote_desktop_hwnd(hwnd) {
        anyhow::bail!("in-place replacement is disabled in remote desktop and terminal windows");
    }
    if contains_rtl(old) {
        anyhow::bail!("in-place replacement is skipped for RTL/BiDi text to prevent visual selection corruption");
    }
    if foreground_is_elevated() {
        copy_private(new)?;
        anyhow::bail!("This window runs as administrator, so Windows blocks typing into it. The text is on your clipboard — press Ctrl+V.");
    }
    // One Left press moves over one grapheme cluster, not one char: CRLF is one step, and combining
    // marks join the base letter. Counting chars would select past the draft.
    let raw_old = old.replace('\r', "");
    let n = raw_old.graphemes(true).count();
    if n == 0 || n > 1500 {
        anyhow::bail!("nothing to replace");
    }
    // Check the draft is really what sits before the caret (the user may have clicked or typed
    // since). Apps without a text pattern return nothing; those rely on the caller's user-input guard.
    let before = text_before_caret(raw_old.chars().count() + 8).replace('\r', "");
    // A long draft is read back only partly (the reader stops at 800 characters): compare what fits.
    let tail: String = raw_old.chars().skip(raw_old.chars().count().saturating_sub(before.chars().count())).collect();
    if !before.is_empty() && !before.ends_with(&tail) {
        anyhow::bail!("the draft is no longer just before the cursor; leaving the first paste");
    }
    select_back(n);
    std::thread::sleep(Duration::from_millis(50));
    paste_for(new, false)
}

fn select_back(n: usize) {
    // Send Shift+Left in small chunks with KEYEVENTF_EXTENDEDKEY (set by `key`) so long drafts
    // never overflow the target app's input queue or drop selection steps.
    send_keys(&[key(VK_SHIFT, false)]);
    std::thread::sleep(Duration::from_millis(10));
    let mut remaining = n;
    while remaining > 0 {
        let batch = remaining.min(24);
        let mut inputs = Vec::with_capacity(batch * 2);
        for _ in 0..batch {
            inputs.push(key(VK_LEFT, false));
            inputs.push(key(VK_LEFT, true));
        }
        send_keys(&inputs);
        remaining -= batch;
        if remaining > 0 {
            std::thread::sleep(Duration::from_millis(4));
        }
    }
    std::thread::sleep(Duration::from_millis(10));
    send_keys(&[key(VK_SHIFT, true)]);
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
        let Ok(pattern) = focused.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id) else {
            return String::new();
        };
        let mut active = windows::core::BOOL(0);
        let Ok(range) = pattern.GetCaretRange(&mut active) else { return String::new() };
        let back = max_chars.min(800) as i32;
        let _ = range.MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -back);
        let Ok(text) = range.GetText(back.max(1)) else { return String::new() };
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
    match saved {
        SavedClipboard::Text(p) => {
            let _ = set_private(cb, &p);
        }
        SavedClipboard::Image { width, height, bytes } => {
            let _ = cb.set_image(arboard::ImageData { width, height, bytes: std::borrow::Cow::Owned(bytes) });
        }
        SavedClipboard::Empty => {
            let _ = cb.clear();
        }
    }
}

pub fn paste_for(text: &str, remote: bool) -> anyhow::Result<()> {
    if foreground_is_elevated() {
        let mut cb = open_clipboard()?;
        CLIPBOARD_GEN.fetch_add(1, Ordering::SeqCst);
        set_private(&mut cb, text)?;
        anyhow::bail!("This window runs as administrator, so Windows blocks typing into it. The text is on your clipboard — press Ctrl+V.");
    }
    let mut cb = open_clipboard()?;
    let previous = save_clipboard(&mut cb);
    let generation = CLIPBOARD_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    set_private(&mut cb, text)?;
    // RDP syncs the host clipboard over a virtual channel (`rdpclip.exe`), which takes ~150-300 ms
    // rather than ~50 ms locally. Give it enough time so Ctrl+V reads our new text once.
    std::thread::sleep(Duration::from_millis(if remote { 220 } else { 70 }));
    ctrl_combo(0x56, remote); // V
    let ours = text.to_string();
    let restore_ms = if remote { 2500 } else { 1500 };
    std::thread::spawn(move || {
        // Wake periodically so if a newer dictation supersedes this restore, any saved clipboard
        // buffer (e.g. a screenshot) is dropped immediately rather than held for the full delay.
        let mut slept = 0u64;
        while slept < restore_ms {
            let step = (restore_ms - slept).min(150);
            std::thread::sleep(Duration::from_millis(step));
            slept += step;
            if CLIPBOARD_GEN.load(Ordering::SeqCst) != generation {
                return;
            }
        }
        let Ok(mut cb) = open_clipboard() else { return };
        if cb.get_text().ok().as_deref() == Some(ours.as_str()) {
            restore_clipboard(&mut cb, previous);
        }
    });
    Ok(())
}

/// Copy the current selection of the focused app. Returns None if nothing is selected.
pub fn copy_selection() -> Option<String> {
    let remote = is_remote_desktop_hwnd(foreground());
    let mut cb = open_clipboard().ok()?;
    let previous = save_clipboard(&mut cb);
    let marker = "\u{2063}seda-empty\u{2063}";
    CLIPBOARD_GEN.fetch_add(1, Ordering::SeqCst);
    set_private(&mut cb, marker).ok()?;
    if remote {
        std::thread::sleep(Duration::from_millis(120));
    }
    ctrl_combo(0x43, remote); // C
    let t = Instant::now();
    let mut got = None;
    let wait = Duration::from_millis(if remote { 1000 } else { 600 });
    while t.elapsed() < wait {
        std::thread::sleep(Duration::from_millis(30));
        if let Ok(s) = cb.get_text() {
            if s != marker {
                got = Some(s);
                break;
            }
        }
    }
    restore_clipboard(&mut cb, previous);
    got.filter(|s| !s.trim().is_empty())
}

/// Put text on the clipboard (kept out of clipboard history) without pasting it.
pub fn copy_private(text: &str) -> anyhow::Result<()> {
    let mut cb = open_clipboard()?;
    CLIPBOARD_GEN.fetch_add(1, Ordering::SeqCst);
    set_private(&mut cb, text)?;
    Ok(())
}

fn window_class(hwnd: isize) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(HWND(hwnd as _), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// A console or terminal window (cmd, PowerShell, Windows Terminal), where Enter runs a command
/// and Shift+Left cannot select text.
pub fn is_console(hwnd: isize) -> bool {
    let class = window_class(hwnd);
    matches!(class.as_str(), "ConsoleWindowClass" | "CASCADIA_HOSTING_WINDOW_CLASS" | "PseudoConsoleWindow" | "mintty")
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
        || has(&["gmail", "outlook", "inbox", "- mail", "compose", "proton mail"])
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

/// Make an overlay window never take focus and let clicks pass through it.
/// Turn the pill window into a bare overlay: no title bar or frame (some systems drew a "Seda pill"
/// caption and a grey box), never takes focus, clicks pass through.
/// Frameless, never takes focus, not in Alt+Tab. click_through: clicks pass to the window below.
pub fn make_overlay(hwnd: isize, click_through: bool) {
    unsafe {
        let h = HWND(hwnd as _);
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        let strip = (WS_CAPTION.0 | WS_THICKFRAME.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_BORDER.0 | WS_DLGFRAME.0) as isize;
        SetWindowLongPtrW(h, GWL_STYLE, (style & !strip) | WS_POPUP.0 as isize);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        // Drop TRANSPARENT too, or turning click-through off would leave the old flag in place
        // and the circle could never receive a click.
        let drop = (WS_EX_WINDOWEDGE.0 | WS_EX_CLIENTEDGE.0 | WS_EX_DLGMODALFRAME.0 | WS_EX_TRANSPARENT.0) as isize;
        let mut flags = (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0) as isize;
        if click_through {
            flags |= WS_EX_TRANSPARENT.0 as isize;
        }
        SetWindowLongPtrW(h, GWL_EXSTYLE, (ex & !drop) | flags);
        let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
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

/// Centre of the active window (screen pixels): tells which monitor you're typing on.
pub fn foreground_center() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect};
    unsafe {
        let h = GetForegroundWindow();
        if h.0.is_null() {
            return None;
        }
        let mut r = RECT::default();
        GetWindowRect(h, &mut r).ok()?;
        (r.right > r.left).then_some(((r.left + r.right) / 2, (r.top + r.bottom) / 2))
    }
}

pub fn show_no_activate(hwnd: isize) {
    unsafe {
        let _ = ShowWindow(HWND(hwnd as _), SW_SHOWNOACTIVATE);
    }
}

pub fn hide(hwnd: isize) {
    unsafe {
        let _ = ShowWindow(HWND(hwnd as _), SW_HIDE);
    }
}

/// All processes listening on loopback/wildcard:`port` (IPv4). Seda only talks to its writing AI
/// when the sole listener on `port` is the exact child process it started.
pub fn tcp_listener_pids(port: u16) -> Vec<u32> {
    use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER};
    use windows::Win32::Networking::WinSock::AF_INET;
    let loopback = u32::from_ne_bytes([127, 0, 0, 1]);
    unsafe {
        let mut size = 0u32;
        let _ = GetExtendedTcpTable(None, &mut size, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_LISTENER, 0);
        for _ in 0..3 {
            let words = (size as usize + 1024).div_ceil(std::mem::size_of::<u32>()).max(64);
            let mut buf = vec![0u32; words];
            let mut buf_bytes = (buf.len() * std::mem::size_of::<u32>()) as u32;
            let rc = GetExtendedTcpTable(Some(buf.as_mut_ptr() as *mut _), &mut buf_bytes, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_LISTENER, 0);
            if rc == 122 {
                // ERROR_INSUFFICIENT_BUFFER: table grew between size query and read; retry.
                size = buf_bytes;
                continue;
            }
            if rc != 0 {
                return Vec::new();
            }
            let table = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
            let rows = std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize);
            return rows
                .iter()
                .filter(|r| {
                    u16::from_be((r.dwLocalPort & 0xFFFF) as u16) == port
                        && (r.dwLocalAddr == loopback || r.dwLocalAddr == 0)
                })
                .map(|r| r.dwOwningPid)
                .collect();
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_keys_include_arrows_and_nav() {
        assert!(is_extended_key(VK_LEFT));
        assert!(is_extended_key(0x27)); // VK_RIGHT
        assert!(is_extended_key(0x2E)); // VK_DELETE
        assert!(is_extended_key(VK_RCONTROL));
        assert!(!is_extended_key(0x56)); // V
        assert!(!is_extended_key(VK_SHIFT));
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
}