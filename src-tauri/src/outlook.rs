//! The Outlook appointment happening right now: subject and the other people.
//! Used when a meeting starts, so the notes can say Bob instead of "Them".
//! Outlook has to already be open. A closed Outlook is left closed.
use crate::smart::{self, Appointment};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SCRIPT: &str = r#"
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$OutputEncoding = [Console]::OutputEncoding
$ErrorActionPreference = 'Stop'
if (-not (Get-Process OUTLOOK -ErrorAction SilentlyContinue)) { exit 0 }
try {
  $ol = [Runtime.InteropServices.Marshal]::GetActiveObject('Outlook.Application')
} catch {
  exit 0
}
try {
  $ns = $ol.GetNamespace('MAPI')
  $cal = $ns.GetDefaultFolder(9)
  $items = $cal.Items
  $items.Sort('[Start]')
  $items.IncludeRecurrences = $true
  $now = Get-Date
  $from = $now.AddHours(-12)
  $to = $now.AddHours(12)
  $inv = [System.Globalization.CultureInfo]::InvariantCulture
  $filter = "[End] >= '" + $from.ToString('MM/dd/yyyy hh:mm tt', $inv) + "' AND [Start] <= '" + $to.ToString('MM/dd/yyyy hh:mm tt', $inv) + "'"
  $window = $null
  $descFallback = $false
  try {
    $window = $items.Restrict($filter)
  } catch {
    $items.Sort('[Start]', $true)
    $window = $items
    $descFallback = $true
  }
  $count = 0
  foreach ($item in $window) {
    $count++
    if ($count -gt 200) { break }
    try {
      if (-not $descFallback -and $item.Start -gt $to) { break }
      if ($descFallback -and $item.End -lt $from) { break }
      if ($item.End -lt $from) { continue }
      if ($item.Start -le $now -and $item.End -ge $now -and -not $item.AllDayEvent) {
        # Reject canceled meetings (MeetingStatus 5/7), unaccepted/tentative/declined invites
        # (ResponseStatus 2/4/5), and solo personal blocks (no recipients) so Focus Time never
        # attaches to a real call.
        $ms = 0
        $rs = 0
        try { $ms = [int]$item.MeetingStatus } catch {}
        try { $rs = [int]$item.ResponseStatus } catch {}
        if ($ms -eq 5 -or $ms -eq 7) { continue }
        if ($ms -ne 0 -and $rs -ne 1 -and $rs -ne 3) { continue }
        $rcpts = @($item.Recipients)
        if ($ms -eq 0 -and $rcpts.Count -eq 0) { continue }
        $meName = ""
        $meAddr = ""
        try {
          if ($ns.CurrentUser) {
            if ($ns.CurrentUser.Name) { $meName = [string]$ns.CurrentUser.Name }
            if ($ns.CurrentUser.Address) { $meAddr = [string]$ns.CurrentUser.Address }
            try {
              $ex = $ns.CurrentUser.AddressEntry.GetExchangeUser()
              if ($ex -and $ex.PrimarySmtpAddress) { $meAddr = [string]$ex.PrimarySmtpAddress }
            } catch {}
          }
        } catch {}
        $names = @()
        if ($item.Organizer) { $names += [string]$item.Organizer }
        foreach ($r in $rcpts) { if ($r.Name) { $names += [string]$r.Name } }
        [pscustomobject]@{ subject = [string]$item.Subject; people = $names; me_name = $meName; me_email = $meAddr } | ConvertTo-Json -Compress
        exit 0
      }
    } catch {}
  }
} catch {}
exit 0
"#;

/// The appointment that contains the current time, or nothing if Outlook is closed or has no match.
pub fn current(user_name: &str, email: &str) -> Option<Appointment> {
    let ps = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(ps)
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    });
    let started = Instant::now();
    loop {
        if started.elapsed() > Duration::from_secs(12) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return None;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().ok()?;
                if !status.success() {
                    return None;
                }
                let parsed = smart::parse_appointment(&out)?;
                // Also exclude the signed-in Outlook user (MAPI CurrentUser) so empty/nickname
                // settings.user_name can NEVER leave the user themselves inside `people`!
                let val: Option<serde_json::Value> = serde_json::from_str(out.trim().trim_start_matches('\u{feff}')).ok();
                let ol_me_name = val.as_ref().and_then(|v| v.get("me_name")).and_then(|v| v.as_str()).unwrap_or("");
                let ol_me_email = val.as_ref().and_then(|v| v.get("me_email")).and_then(|v| v.as_str()).unwrap_or("");
                let mut people = smart::other_people(&parsed.people, user_name, email);
                if !ol_me_name.is_empty() || !ol_me_email.is_empty() {
                    people = smart::other_people(&people, ol_me_name, ol_me_email);
                }
                if parsed.subject.is_empty() && people.is_empty() {
                    return None;
                }
                return Some(Appointment { subject: parsed.subject, people });
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}
