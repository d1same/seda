//! Windows DPAPI credential storage (`sync_auth.bin`) and RFC 8252 loopback OAuth2 + PKCE flow.
//! Tokens and derived E2E keys are encrypted with `CryptProtectData` (current Windows user scope)
//! and never stored in `settings.json` or logged.
use super::crypto::{b64url_decode, b64url_encode, ct_eq, pkce_pair};
use super::transport::{TokenResponse, build_authorize_url, exchange_code, fetch_profile};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const DPAPI_ENTROPY: &[u8] = b"seda-onedrive-sync-v1";

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct StoredAuth {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_ms: i64,
    pub account_name: String,
    pub account_email: String,
    #[serde(default)]
    pub vault_key_b64: String,
    #[serde(default)]
    pub vault_salt: String,
}

impl StoredAuth {
    pub fn vault_key(&self) -> Option<Zeroizing<[u8; 32]>> {
        if self.vault_key_b64.is_empty() {
            return None;
        }
        let bytes = b64url_decode(&self.vault_key_b64).ok()?;
        if bytes.len() != 32 {
            return None;
        }
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(&bytes);
        Some(out)
    }

    pub fn set_vault_key(&mut self, key: Option<&[u8; 32]>, salt: Option<&str>) {
        if let Some(k) = key {
            self.vault_key_b64 = b64url_encode(k);
            self.vault_salt = salt.unwrap_or_default().to_string();
        } else {
            self.vault_key_b64.clear();
            self.vault_salt.clear();
        }
    }
}

fn auth_path() -> PathBuf {
    crate::settings::data_dir().join("sync_auth.bin")
}

#[cfg(windows)]
fn dpapi_protect(plain: &[u8]) -> anyhow::Result<Vec<u8>> {
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData};
    let in_blob = CRYPT_INTEGER_BLOB { cbData: plain.len() as u32, pbData: plain.as_ptr() as *mut u8 };
    let ent_blob = CRYPT_INTEGER_BLOB { cbData: DPAPI_ENTROPY.len() as u32, pbData: DPAPI_ENTROPY.as_ptr() as *mut u8 };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(&in_blob, None, Some(&ent_blob), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out_blob)
            .map_err(|e| anyhow::anyhow!("DPAPI protect failed: {e}"))?;
        let res = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec();
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(out_blob.pbData as _)));
        Ok(res)
    }
}

#[cfg(windows)]
fn dpapi_unprotect(cipher: &[u8]) -> anyhow::Result<Zeroizing<Vec<u8>>> {
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData};
    let in_blob = CRYPT_INTEGER_BLOB { cbData: cipher.len() as u32, pbData: cipher.as_ptr() as *mut u8 };
    let ent_blob = CRYPT_INTEGER_BLOB { cbData: DPAPI_ENTROPY.len() as u32, pbData: DPAPI_ENTROPY.as_ptr() as *mut u8 };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(&in_blob, None, Some(&ent_blob), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out_blob)
            .map_err(|e| anyhow::anyhow!("DPAPI unprotect failed: {e}"))?;
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let res = Zeroizing::new(slice.to_vec());
        // Zero Windows heap buffer before freeing.
        std::ptr::write_bytes(out_blob.pbData, 0, out_blob.cbData as usize);
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(out_blob.pbData as _)));
        Ok(res)
    }
}

pub fn load_auth() -> Option<StoredAuth> {
    let raw = std::fs::read(auth_path()).ok()?;
    let plain = dpapi_unprotect(&raw).ok()?;
    serde_json::from_slice(&plain).ok()
}

pub fn save_auth(auth: &StoredAuth) -> anyhow::Result<()> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let plain = Zeroizing::new(serde_json::to_vec(auth)?);
    let protected = dpapi_protect(&plain)?;
    let target = auth_path();
    let tmp = target.with_extension(format!("tmp.{}.{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&protected)?;
        let _ = f.sync_all();
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub fn clear_auth() {
    let _ = std::fs::remove_file(auth_path());
}

#[cfg(windows)]
fn open_browser(url: &str) -> anyhow::Result<()> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};
    let wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let h = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if (h.0 as isize) <= 32 {
        anyhow::bail!("Could not launch your default browser for Microsoft sign-in.");
    }
    Ok(())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query_params(request_line: &str) -> Vec<(String, String)> {
    let target = request_line.split_whitespace().nth(1).unwrap_or("");
    let Some((_, query)) = target.split_once('?') else { return Vec::new() };
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(pair), String::new()),
        })
        .collect()
}

fn write_http_page(stream: &mut std::net::TcpStream, status: &str, title: &str, detail: &str) {
    let esc = |s: &str| {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
    };
    let body = format!(
        "<!doctype html><html><head><meta charset='utf-8'><title>{}</title>\
         <style>body{{font-family:system-ui,sans-serif;max-width:460px;margin:72px auto;padding:0 20px;color:#1c1917;background:#faf8f5}}\
         h1{{font-size:20px;margin-bottom:8px}}p{{color:#57534e;line-height:1.5}}</style></head>\
         <body><h1>{}</h1><p>{}</p></body></html>",
        esc(title),
        esc(title),
        esc(detail)
    );
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

/// Bind both `127.0.0.1:<port>` and `[::1]:<port>` on the same ephemeral port so another local
/// user on a shared Windows host cannot hijack `http://localhost:<port>/callback` via IPv6.
/// Only allows IPv4-only if `[::1]:0` confirms IPv6 loopback itself is unavailable on the host.
fn bind_loopback_dual_stack() -> anyhow::Result<(TcpListener, Option<TcpListener>, u16)> {
    let ipv6_supported = TcpListener::bind(SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], 0))).is_ok();
    for _ in 0..32 {
        let v4 = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| anyhow::anyhow!("Could not open local sign-in port: {e}"))?;
        let port = v4.local_addr()?.port();
        if !ipv6_supported {
            v4.set_nonblocking(true)?;
            return Ok((v4, None, port));
        }
        match TcpListener::bind(SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port))) {
            Ok(v6) => {
                v4.set_nonblocking(true)?;
                v6.set_nonblocking(true)?;
                return Ok((v4, Some(v6), port));
            }
            Err(_) => continue,
        }
    }
    anyhow::bail!("Could not reserve an exclusive local sign-in port on both IPv4 and IPv6.")
}

/// Interactive RFC 8252 browser OAuth2 + PKCE sign-in on Windows using exclusive dual-stack `localhost`.
pub fn run_loopback_oauth(client_id: &str, cancel: &AtomicBool) -> anyhow::Result<(TokenResponse, String, String)> {
    let (state, verifier, challenge) = pkce_pair()?;
    let (v4, v6, port) = bind_loopback_dual_stack()?;

    let redirect_uri = format!("http://localhost:{port}/callback");
    let auth_url = build_authorize_url(client_id, &redirect_uri, &state, &challenge);
    open_browser(&auth_url)?;

    let deadline = Instant::now() + Duration::from_secs(180);
    let code = loop {
        if cancel.load(Ordering::SeqCst) {
            anyhow::bail!("Sign-in cancelled.");
        }
        if Instant::now() >= deadline {
            anyhow::bail!("Microsoft sign-in timed out. Please try again.");
        }
        let accepted = v4
            .accept()
            .ok()
            .or_else(|| v6.as_ref().and_then(|l| l.accept().ok()));
        let Some((mut stream, _)) = accepted else {
            std::thread::sleep(Duration::from_millis(80));
            continue;
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0u8; 8192];
        let n = stream.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        let first_line = req.lines().next().unwrap_or("");
        if !first_line.contains("/callback") {
            write_http_page(&mut stream, "404 Not Found", "Not found", "Return to Seda.");
            continue;
        }
        let params = parse_query_params(first_line);
        let get = |k: &str| params.iter().find(|(pk, _)| pk == k).map(|(_, v)| v.clone());
        if let Some(err) = get("error") {
            let desc = get("error_description").unwrap_or_else(|| err.clone());
            write_http_page(&mut stream, "400 Bad Request", "Sign-in was not completed", &desc);
            anyhow::bail!("Microsoft sign-in declined: {desc}");
        }
        let got_state = get("state").unwrap_or_default();
        let got_code = get("code").unwrap_or_default();
        if !ct_eq(got_state.as_bytes(), state.as_bytes()) || got_code.is_empty() {
            write_http_page(&mut stream, "400 Bad Request", "Invalid sign-in response", "State mismatch. Please retry from Seda.");
            anyhow::bail!("OAuth state mismatch — aborted for safety.");
        }
        write_http_page(
            &mut stream,
            "200 OK",
            "Signed in to Seda",
            "OneDrive sync is connecting. You can close this tab and return to Seda.",
        );
        break got_code;
    };

    if cancel.load(Ordering::SeqCst) {
        anyhow::bail!("Sign-in cancelled.");
    }
    let tokens = exchange_code(client_id, &redirect_uri, &code, &verifier)?;
    if cancel.load(Ordering::SeqCst) {
        anyhow::bail!("Sign-in cancelled.");
    }
    let (name, email) = fetch_profile(&tokens.access_token).unwrap_or_else(|_| ("OneDrive user".into(), String::new()));
    if cancel.load(Ordering::SeqCst) {
        anyhow::bail!("Sign-in cancelled.");
    }
    Ok((tokens, name, email))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_stack_loopback_bind_owns_both_v4_and_v6_when_available() {
        let (v4, v6, port) = bind_loopback_dual_stack().unwrap();
        assert_eq!(v4.local_addr().unwrap().port(), port);
        if let Some(l6) = v6 {
            assert_eq!(l6.local_addr().unwrap().port(), port);
            // Attempting a second bind on [::1]:port must fail because we hold exclusive ownership.
            assert!(TcpListener::bind(SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port))).is_err());
        }
    }
}
