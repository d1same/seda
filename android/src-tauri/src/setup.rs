//! First-run model download with resumable HTTP Range + SHA-256 verification.
//! Models live inside `<appDataDir>/models` so everything stays private to Seda.
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub static CANCEL: AtomicBool = AtomicBool::new(false);

pub fn models_dir() -> PathBuf {
    let d = crate::settings::data_dir().join("models");
    let _ = std::fs::create_dir_all(&d);
    d
}

#[derive(Serialize, Clone)]
pub struct Hardware {
    pub device: String,
    pub ram_gb: f32,
    /// "light" (Gemma 4 E2B, default on mobile) | "full" (Gemma 4 E4B, 14+ GB flagships)
    pub recommended: &'static str,
}

pub fn hardware() -> Hardware {
    let ram_gb = crate::settings::ram_gb();
    let device = crate::settings::device_name();
    // Recommend Fast notes (Gemma 4 E2B, ~2.9 GB) on all phones >= 7 GB RAM: ~2x faster
    // and cooler on mobile CPUs while keeping 90-95% of E4B quality. E4B stays optional.
    let recommended = if ram_gb >= 7.0 { "light" } else { "speech" };
    Hardware {
        device: if device.is_empty() { "Android device".into() } else { device },
        ram_gb,
        recommended,
    }
}

struct Item {
    id: &'static str,
    name: &'static str,
    file: &'static str,
    url: &'static str,
    sha256: &'static str,
    approx_mb: u32,
}

const SPEECH_FAST: Item = Item {
    id: "speech",
    name: "Fast mobile speech model",
    file: "ggml-small-q5_1.bin",
    url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-small-q5_1.bin",
    sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
    approx_mb: 181,
};

const SPEECH_FA: Item = Item {
    id: "speech",
    name: "Persian + English speech model",
    file: "ggml-fa-turbo-q5_0.bin",
    url: "https://github.com/d1same/seda-models/releases/download/v1/ggml-fa-turbo-q5_0.bin",
    sha256: "6debcd339f7504abd0e5328776900bf4bda67280353f5754277684ff7626dec1",
    approx_mb: 548,
};

const SPEECH_MULTI: Item = Item {
    id: "speech",
    name: "High-accuracy speech model",
    file: "ggml-large-v3-turbo-q5_0.bin",
    url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-large-v3-turbo-q5_0.bin",
    sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
    approx_mb: 548,
};

const VAD: Item = Item {
    id: "vad",
    name: "Voice activity detector",
    file: "ggml-silero-v6.2.0.bin",
    url: "https://huggingface.co/ggml-org/whisper-vad/resolve/9ffd54a1e1ee413ddf265af9913beaf518d1639b/ggml-silero-v6.2.0.bin",
    sha256: "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987",
    approx_mb: 1,
};

const LLM_LIGHT: Item = Item {
    id: "llm",
    name: "Notes AI (Gemma 4 E2B — fast)",
    file: "gemma-4-E2B-it-Q4_K_M.gguf",
    url: "https://huggingface.co/unsloth/gemma-4-E2B-it-GGUF/resolve/0314792d7f1f7e229411f620751375812bb9faf2/gemma-4-E2B-it-Q4_K_M.gguf",
    sha256: "740185b21d22ceb83a11c3aa62ad5842ef32c70f6096d756bbee85a1e4ec34b8",
    approx_mb: 2900,
};

const LLM_FULL: Item = Item {
    id: "llm",
    name: "Notes AI (Gemma 4 E4B — best quality)",
    file: "gemma-4-E4B-it-Q4_K_M.gguf",
    url: "https://huggingface.co/unsloth/gemma-4-E4B-it-GGUF/resolve/bfc15c382204943c3a8fff0c750b94ae2364d7a3/gemma-4-E4B-it-Q4_K_M.gguf",
    sha256: "85a896a047553e842f25297ee5b031d64ff30147d9c4af17b1e4b394cd1fab87",
    approx_mb: 4600,
};

fn normalized_mode<'a>(speech_mode: &'a str, _language: &str) -> &'a str {
    match speech_mode {
        "accurate" => "accurate",
        _ => "fast",
    }
}

fn speech_item(language: &str, speech_mode: &str) -> &'static Item {
    if normalized_mode(speech_mode, language) == "fast" {
        &SPEECH_FAST
    } else if language == "fa" {
        &SPEECH_FA
    } else {
        &SPEECH_MULTI
    }
}

fn existing(item: &Item) -> Option<PathBuf> {
    let p = models_dir().join(item.file);
    p.exists().then_some(p)
}

pub fn speech_model_for(language: &str, speech_mode: &str) -> Option<String> {
    existing(speech_item(language, speech_mode)).map(|p| p.to_string_lossy().into_owned())
}

fn package(pack: &str, language: &str, speech_mode: &str) -> Vec<&'static Item> {
    let mut items = vec![speech_item(language, speech_mode), &VAD];
    match pack {
        "full" => items.push(&LLM_FULL),
        "light" => items.push(&LLM_LIGHT),
        _ => {}
    }
    items
}

#[derive(Serialize, Clone)]
pub struct ItemStatus {
    pub id: &'static str,
    pub name: &'static str,
    pub size_mb: u32,
    pub state: &'static str,
    pub path: String,
}

pub fn status(pack: &str, language: &str, speech_mode: &str) -> Vec<ItemStatus> {
    package(pack, language, speech_mode)
        .into_iter()
        .map(|it| {
            let found = existing(it);
            ItemStatus {
                id: it.id,
                name: it.name,
                size_mb: it.approx_mb,
                state: if found.is_some() { "ready" } else { "missing" },
                path: found.unwrap_or_else(|| models_dir().join(it.file)).to_string_lossy().into_owned(),
            }
        })
        .collect()
}

pub fn resolved_paths(pack: &str, language: &str, speech_mode: &str) -> (String, String) {
    let p = |it: &Item| existing(it).unwrap_or_else(|| models_dir().join(it.file)).to_string_lossy().into_owned();
    let llm = if pack == "full" { &LLM_FULL } else { &LLM_LIGHT };
    (p(speech_item(language, speech_mode)), p(llm))
}

pub fn vad_path(speech_model: &str) -> PathBuf {
    let beside = Path::new(speech_model).with_file_name(VAD.file);
    if beside.exists() { beside } else { existing(&VAD).unwrap_or(beside) }
}

pub fn reconcile(s: &mut crate::settings::Settings) -> bool {
    let exists = |p: &str| !p.is_empty() && Path::new(p).exists();
    // Preserve existing downloaded turbo models for users upgrading from v0.4.2/0.4.3 so they
    // aren't forced through Setup again; they can switch to Fast (181 MB) anytime in Settings.
    if s.speech_mode.is_empty() {
        if exists(&s.whisper_model) && (s.whisper_model.ends_with(SPEECH_FA.file) || s.whisper_model.ends_with(SPEECH_MULTI.file)) {
            s.speech_mode = "accurate".into();
        } else if existing(&SPEECH_FAST).is_some() {
            s.speech_mode = "fast".into();
        } else if s.language == "fa" && existing(&SPEECH_FA).is_some() {
            s.speech_mode = "accurate".into();
        } else if s.language != "fa" && existing(&SPEECH_MULTI).is_some() {
            s.speech_mode = "accurate".into();
        } else {
            s.speech_mode = normalized_mode("", &s.language).into();
        }
    }
    let item = speech_item(&s.language, &s.speech_mode);
    if !exists(&s.whisper_model) || !s.whisper_model.ends_with(item.file) {
        s.whisper_model = existing(item).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    }
    if !exists(&s.llm_model) {
        s.llm_model = existing(&LLM_LIGHT)
            .or_else(|| existing(&LLM_FULL))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    let writing_ok = !s.cleanup || exists(&s.llm_model);
    exists(&s.whisper_model) && writing_ok
}

pub fn download_missing(pack: &str, language: &str, speech_mode: &str, progress: &dyn Fn(&str, u64, u64)) -> Result<()> {
    CANCEL.store(false, Ordering::SeqCst);
    for it in package(pack, language, speech_mode) {
        if existing(it).is_some() {
            continue;
        }
        let target = models_dir().join(it.file);
        crate::log::log(format!("downloading {} from {}", it.name, it.url));
        fetch_and_verify(it.url, &target, it.sha256, &|d, t| progress(it.id, d, t)).with_context(|| format!("Downloading {}", it.name))?;
        crate::log::log(format!("downloaded {}", it.name));
    }
    Ok(())
}

fn fetch_and_verify(url: &str, dest: &Path, expected_sha256: &str, progress: &dyn Fn(u64, u64)) -> Result<()> {
    const MAX_DOWNLOAD_BYTES: u64 = 12 * 1024 * 1024 * 1024; // 12 GB hard cap
    let part = dest.with_file_name(format!("{}.part", dest.file_name().unwrap().to_string_lossy()));
    let mut have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(30))
        .tcp_keepalive(Duration::from_secs(30))
        .timeout(None)
        .user_agent("SedaAndroid/0.4")
        .build()?;
    let mut req = client.get(url);
    if have > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
    }
    let mut resp = req.send()?;
    // If a prior download finished writing all bytes to `.part` before crashing/restarting, the
    // server answers 416 Range Not Satisfiable: verify the complete `.part` or restart cleanly.
    if resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && have > 0 {
        if verify(&part, expected_sha256).is_ok() {
            progress(have, have);
            std::fs::rename(&part, dest)?;
            return Ok(());
        }
        let _ = std::fs::remove_file(&part);
        have = 0;
        resp = client.get(url).send()?;
    }
    let mut resp = resp.error_for_status()?;
    let expected_range_prefix = format!("bytes {have}-");
    let resumed = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
        && have > 0
        && resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|cr| cr.starts_with(&expected_range_prefix));
    if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT && !resumed {
        let _ = std::fs::remove_file(&part);
        bail!("Server returned mismatched Content-Range while resuming — tap Retry to restart cleanly.");
    }
    let mut done = if resumed { have } else { 0 };
    let expected_total = resp.content_length().map(|len| done.saturating_add(len));
    if expected_total.is_some_and(|t| t > MAX_DOWNLOAD_BYTES) {
        bail!("Download exceeds safety limit");
    }
    let total = expected_total.unwrap_or(0);
    let mut f = std::fs::OpenOptions::new().create(true).write(true).append(resumed).truncate(!resumed).open(&part)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut last = Instant::now();
    progress(done, total);
    loop {
        if CANCEL.load(Ordering::SeqCst) {
            bail!("Cancelled");
        }
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        done = done.saturating_add(n as u64);
        if done > MAX_DOWNLOAD_BYTES {
            bail!("Download exceeded size safety cap");
        }
        f.write_all(&buf[..n])?;
        if last.elapsed() > Duration::from_millis(180) {
            progress(done, total);
            last = Instant::now();
        }
    }
    f.flush()?;
    drop(f);
    progress(done, total);
    if let Some(exp) = expected_total {
        if done != exp {
            bail!("Download incomplete ({done} of {exp} bytes) — tap Retry to resume");
        }
    }
    // Verify SHA-256 on the staged .part file BEFORE moving into place so an unverified file
    // is never visible at `dest` even briefly.
    verify(&part, expected_sha256)?;
    std::fs::rename(&part, dest)?;
    Ok(())
}

fn verify(path: &Path, expected: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut hasher)?;
    let got = format!("{:x}", hasher.finalize());
    if !got.eq_ignore_ascii_case(expected) {
        let _ = std::fs::remove_file(path);
        crate::log::log(format!("checksum mismatch for {}: expected {expected}, got {got}", path.display()));
        bail!("Download checksum mismatch; file deleted. Please try again.");
    }
    Ok(())
}

/// Remove previously downloaded Seda models (and stale `.part` files) that are no longer active,
/// freeing hundreds of MB to several GB of phone storage after switching models.
pub fn cleanup_unused_models(active_speech: &str, active_llm: &str, cleanup_enabled: bool) -> u64 {
    cleanup_unused_models_in(&models_dir(), active_speech, active_llm, cleanup_enabled)
}

fn cleanup_unused_models_in(dir: &Path, active_speech: &str, active_llm: &str, cleanup_enabled: bool) -> u64 {
    const MANAGED: &[&str] = &[
        SPEECH_FAST.file,
        SPEECH_FA.file,
        SPEECH_MULTI.file,
        LLM_LIGHT.file,
        LLM_FULL.file,
    ];
    let keep_speech = Path::new(active_speech).file_name().and_then(|n| n.to_str()).unwrap_or("");
    let keep_llm = if cleanup_enabled {
        Path::new(active_llm).file_name().and_then(|n| n.to_str()).unwrap_or("")
    } else {
        ""
    };
    let mut freed = 0u64;
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if name == VAD.file || (!keep_speech.is_empty() && name == keep_speech) || (!keep_llm.is_empty() && name == keep_llm) {
            continue;
        }
        let is_managed = MANAGED.contains(&name) || name.ends_with(".part");
        if !is_managed {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if std::fs::remove_file(&path).is_ok() {
            freed += size;
            crate::log::log(format!("removed unused model {name} ({} MB freed)", size / (1024 * 1024)));
        }
    }
    freed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_unused_managed_models_and_parts() {
        let dir = std::env::temp_dir().join(format!("seda-cleanup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let keep_speech = dir.join(SPEECH_FAST.file);
        let old_speech = dir.join(SPEECH_FA.file);
        let keep_llm = dir.join(LLM_LIGHT.file);
        let old_llm = dir.join(LLM_FULL.file);
        let vad = dir.join(VAD.file);
        let stale_part = dir.join("ggml-large-v3-turbo-q5_0.bin.part");
        let custom = dir.join("user-custom.txt");

        for p in [&keep_speech, &old_speech, &keep_llm, &old_llm, &vad, &stale_part, &custom] {
            std::fs::write(p, b"1234567890").unwrap();
        }

        let freed = cleanup_unused_models_in(&dir, &keep_speech.to_string_lossy(), &keep_llm.to_string_lossy(), true);
        assert_eq!(freed, 30);
        assert!(keep_speech.exists());
        assert!(keep_llm.exists());
        assert!(vad.exists());
        assert!(custom.exists());
        assert!(!old_speech.exists());
        assert!(!old_llm.exists());
        assert!(!stale_part.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
