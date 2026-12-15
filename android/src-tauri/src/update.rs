use crate::{log, settings};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

const RELEASES_API: &str = "https://api.github.com/repos/d1same/seda/releases?per_page=100";
const MAX_APK_BYTES: u64 = 300 * 1024 * 1024; // 300 MiB hard cap against disk exhaustion
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Serialize, Clone)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub available: bool,
    pub tag: String,
    pub name: String,
    pub notes: String,
    pub apk_url: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub sha256: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

fn parse_ver(raw: &str) -> Option<(u32, u32, u32)> {
    let s = raw.trim().trim_start_matches("android-v").trim_start_matches('v');
    let core = s.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

fn is_allowed_redirect_url(u: &reqwest::Url) -> bool {
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    match u.host_str() {
        Some("github.com") => u.path().starts_with("/d1same/seda/releases/"),
        Some("objects.githubusercontent.com") | Some("release-assets.githubusercontent.com") => true,
        _ => false,
    }
}

fn client() -> Result<reqwest::blocking::Client> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 6 {
            return attempt.error("Too many redirects");
        }
        if is_allowed_redirect_url(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("Blocked redirect to untrusted host, repo path, or non-HTTPS URL")
        }
    });
    Ok(reqwest::blocking::Client::builder()
        .https_only(true)
        .user_agent(format!("seda-android/{CURRENT_VERSION}"))
        .redirect(policy)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .build()?)
}

pub fn check() -> Result<UpdateInfo> {
    let cur_tuple = parse_ver(CURRENT_VERSION).unwrap_or((0, 0, 0));
    let releases: Vec<GhRelease> = client()?
        .get(RELEASES_API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .context("Couldn't reach GitHub to check for updates")?
        .error_for_status()
        .context("GitHub returned an error while checking updates")?
        .json()
        .context("Couldn't parse GitHub releases response")?;

    let mut best: Option<((u32, u32, u32), UpdateInfo)> = None;
    for r in releases {
        if r.draft || r.prerelease || (!r.tag_name.starts_with('v') && !r.tag_name.starts_with("android-v")) {
            continue;
        }
        let Some(ver_tuple) = parse_ver(&r.tag_name) else { continue };
        let apk = r
            .assets
            .iter()
            .find(|a| a.name.ends_with(".apk") && a.name.to_lowercase().contains("arm64"))
            .or_else(|| r.assets.iter().find(|a| a.name.ends_with(".apk")));
        let Some(apk) = apk else { continue };
        let ver_str = format!("{}.{}.{}", ver_tuple.0, ver_tuple.1, ver_tuple.2);
        let sha256 = apk
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap_or_default();
        let info = UpdateInfo {
            current: CURRENT_VERSION.to_string(),
            latest: ver_str,
            available: ver_tuple > cur_tuple,
            tag: r.tag_name,
            name: r.name.unwrap_or_else(|| "Seda for Android".into()),
            notes: r.body.unwrap_or_default(),
            apk_url: apk.browser_download_url.clone(),
            size_bytes: apk.size,
            sha256,
        };
        if best.as_ref().map_or(true, |(b, _)| ver_tuple > *b) {
            best = Some((ver_tuple, info));
        }
    }

    match best {
        Some((_, info)) => Ok(info),
        None => Ok(UpdateInfo {
            current: CURRENT_VERSION.to_string(),
            latest: CURRENT_VERSION.to_string(),
            available: false,
            tag: format!("v{CURRENT_VERSION}"),
            name: format!("Seda {CURRENT_VERSION}"),
            notes: String::new(),
            apk_url: String::new(),
            size_bytes: 0,
            sha256: String::new(),
        }),
    }
}

pub fn download_apk(apk_url: &str, on_progress: &dyn Fn(u64, u64)) -> Result<String> {
    let parsed = reqwest::Url::parse(apk_url).context("Invalid update URL")?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str() != Some("github.com")
        || !parsed.path().starts_with("/d1same/seda/releases/download/")
        || !parsed.path().ends_with(".apk")
    {
        bail!("Refusing to download update from untrusted URL");
    }
    // Re-query GitHub releases metadata to bind the requested URL to a strictly newer stable
    // release and obtain its SHA-256 digest (when provided by GitHub Releases API).
    let expected = check()?;
    if !expected.available || expected.apk_url != apk_url {
        bail!("Update URL does not match the latest newer stable release.");
    }
    let dir = settings::data_dir().join("updates");
    fs::create_dir_all(&dir)?;
    let part = dir.join("seda-update.apk.part");
    let final_path = dir.join("seda-update.apk");
    let _ = fs::remove_file(&part);

    log::log(format!("update: downloading {apk_url}"));
    let mut resp = client()?
        .get(apk_url)
        .send()
        .context("Couldn't start update download")?
        .error_for_status()
        .context("Update download failed")?;

    let total = resp.content_length().unwrap_or(0);
    if total > MAX_APK_BYTES {
        bail!("Update APK exceeds maximum allowed size ({MAX_APK_BYTES} bytes)");
    }
    let mut out = File::create(&part).context("Couldn't create update file")?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut done: u64 = 0;
    let mut magic = [0u8; 4];
    let mut magic_len = 0usize;
    let mut hasher = Sha256::new();
    let mut last_emit = Instant::now() - Duration::from_secs(1);

    loop {
        let n = resp.read(&mut buf).context("Connection dropped while downloading update")?;
        if n == 0 {
            break;
        }
        if done + (n as u64) > MAX_APK_BYTES {
            drop(out);
            let _ = fs::remove_file(&part);
            bail!("Update APK exceeded maximum allowed size ({MAX_APK_BYTES} bytes)");
        }
        if magic_len < 4 {
            let take = (4 - magic_len).min(n);
            magic[magic_len..magic_len + take].copy_from_slice(&buf[..take]);
            magic_len += take;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
        done += n as u64;
        if last_emit.elapsed() >= Duration::from_millis(120) {
            on_progress(done, total);
            last_emit = Instant::now();
        }
    }
    out.flush()?;
    drop(out);

    if total > 0 && done != total {
        let _ = fs::remove_file(&part);
        bail!("Update download incomplete ({done} of {total} bytes). Please try again.");
    }
    if done < 1_000_000 || &magic != b"PK\x03\x04" {
        let _ = fs::remove_file(&part);
        bail!("Downloaded file is not a valid APK");
    }
    if !expected.sha256.is_empty() {
        let actual: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if actual != expected.sha256 {
            let _ = fs::remove_file(&part);
            bail!("Update APK SHA-256 verification failed — aborted for safety.");
        }
    }
    let _ = fs::remove_file(&final_path);
    fs::rename(&part, &final_path)?;
    on_progress(done, if total > 0 { total } else { done });
    log::log(format!("update: downloaded {} bytes to {}", done, final_path.display()));
    Ok(final_path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ver_and_prerelease_deserialization() {
        assert_eq!(parse_ver("android-v0.4.20"), Some((0, 4, 20)));
        assert_eq!(parse_ver("v1.2.3-beta.1"), Some((1, 2, 3)));
        let r: GhRelease = serde_json::from_str(r#"{"tag_name":"v0.5.0-rc1","prerelease":true,"assets":[]}"#).unwrap();
        assert!(r.prerelease);
    }

    #[test]
    fn redirect_policy_blocks_other_github_repos_and_non_https() {
        assert!(is_allowed_redirect_url(&reqwest::Url::parse("https://github.com/d1same/seda/releases/download/v1.0.0/app.apk").unwrap()));
        assert!(is_allowed_redirect_url(&reqwest::Url::parse("https://objects.githubusercontent.com/github-production-release-asset/123").unwrap()));
        assert!(!is_allowed_redirect_url(&reqwest::Url::parse("https://github.com/attacker/evil/releases/download/v1/app.apk").unwrap()));
        assert!(!is_allowed_redirect_url(&reqwest::Url::parse("http://github.com/d1same/seda/releases/download/v1/app.apk").unwrap()));
        assert!(!is_allowed_redirect_url(&reqwest::Url::parse("https://evil.example/app.apk").unwrap()));
    }
}
