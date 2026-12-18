//! First-run setup: look at the hardware, pick a model package, find models already on this PC,
//! and download the rest (resumable, with progress) into %LOCALAPPDATA%\Seda\models.
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub static CANCEL: AtomicBool = AtomicBool::new(false);

/// Outside the install folder (%LOCALAPPDATA%\Seda), so uninstalling or updating never deletes 5 GB of models.
pub fn models_dir() -> PathBuf {
    let d = dirs::data_local_dir().unwrap_or_default().join("SedaModels");
    let _ = std::fs::create_dir_all(&d);
    d
}

// ---------- hardware ----------

#[derive(Serialize, Clone)]
pub struct Hardware {
    pub gpu: String,
    pub vram_gb: f32,
    pub ram_gb: f32,
    pub integrated: bool,
    /// "full" | "light" | "speech"
    pub recommended: &'static str,
}

pub fn hardware() -> Hardware {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
    use windows::Win32::System::SystemInformation::{GetPhysicallyInstalledSystemMemory, GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut ms = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // Show what's physically installed (e.g. 32 GB), not what's left after the GPU reserves its share.
    let mut installed_kb = 0u64;
    let ram_gb = if unsafe { GetPhysicallyInstalledSystemMemory(&mut installed_kb) }.is_ok() && installed_kb > 0 {
        installed_kb as f32 / (1024.0 * 1024.0)
    } else {
        unsafe { GlobalMemoryStatusEx(&mut ms) }.map(|_| ms.ullTotalPhys as f32 / (1024.0 * 1024.0 * 1024.0)).unwrap_or(0.0)
    };

    // Pick the adapter with the most dedicated memory, ignoring software renderers.
    let (mut gpu, mut vram, mut shared) = (String::from("No graphics card found"), 0u64, 0u64);
    if let Ok(factory) = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() } {
        for i in 0.. {
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
            let Ok(d) = (unsafe { adapter.GetDesc1() }) else { continue };
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            if vram == 0 || d.DedicatedVideoMemory as u64 > vram {
                let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                gpu = String::from_utf16_lossy(&d.Description[..end]).trim().to_string();
                vram = d.DedicatedVideoMemory as u64;
                shared = d.SharedSystemMemory as u64;
            }
        }
    }
    // Integrated GPUs report little dedicated memory and borrow system RAM instead.
    // AMD/Intel integrated GPUs reserve a few GB of RAM as "dedicated" but mostly borrow shared memory.
    let integrated = vram < 4_500_000_000 && shared > vram * 2;
    // Recommend Gemma 4 E4B ("full", ~5.8 GB active RAM) only on 24 GB+ RAM PCs or discrete GPUs
    // with >= 8 GB VRAM; 16 GB laptops stay snappy and avoid swap thrashing with Gemma 4 E2B ("light").
    let recommended = if ram_gb >= 23.0 || (!integrated && vram >= 7_500_000_000) {
        "full"
    } else if ram_gb >= 7.5 {
        "light"
    } else {
        "speech"
    };
    Hardware { gpu, vram_gb: vram as f32 / 1e9, ram_gb, integrated, recommended }
}

// ---------- catalog ----------

struct Item {
    id: &'static str,
    name: &'static str,
    /// File name inside models_dir() (for zips: the file we need after unpacking).
    file: &'static str,
    url: &'static str,
    /// SHA-256 of the download (as published by its host). A mismatch is refused: a hacked or
    /// tampered host can't slip in a different program or model.
    sha256: &'static str,
    approx_mb: u32,
    /// Places this file may already exist on this PC, relative to the user's home folder.
    known: &'static [&'static str],
    zip_into: Option<&'static str>,
}

/// Persian: Whisper turbo fine-tuned on Persian (vhdm, MIT); 1.7% CER in our bake-off.
const SPEECH_FA: Item = Item {
    id: "speech",
    name: "Persian speech model",
    file: "ggml-fa-turbo-q5_0.bin",
    url: "https://github.com/d1same/seda-models/releases/download/v1/ggml-fa-turbo-q5_0.bin",
    sha256: "6debcd339f7504abd0e5328776900bf4bda67280353f5754277684ff7626dec1",
    approx_mb: 548,
    known: &[],
    zip_into: None,
};
/// Every other language: OpenAI's Whisper large-v3-turbo, as published by the whisper.cpp project.
const SPEECH_MULTI: Item = Item {
    id: "speech",
    name: "Speech model (multilingual)",
    file: "ggml-large-v3-turbo-q5_0.bin",
    url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-large-v3-turbo-q5_0.bin",
    sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
    approx_mb: 548,
    known: &[],
    zip_into: None,
};
const VAD: Item = Item {
    id: "vad",
    name: "Voice detector",
    file: "ggml-silero-v6.2.0.bin",
    url: "https://huggingface.co/ggml-org/whisper-vad/resolve/9ffd54a1e1ee413ddf265af9913beaf518d1639b/ggml-silero-v6.2.0.bin",
    sha256: "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987",
    approx_mb: 1,
    known: &[],
    zip_into: None,
};
const SERVER: Item = Item {
    id: "server",
    name: "AI engine (llama.cpp, GPU)",
    file: r"llama\llama-server.exe",
    url: "https://github.com/ggml-org/llama.cpp/releases/download/b11819/llama-b11819-bin-win-vulkan-x64.zip",
    sha256: "c3b2484d18258425fe3f69d0b6d07dce01501d6e010578dad3e53150a30df557",
    approx_mb: 35,
    known: &[],
    zip_into: Some("llama"),
};
const LLM_FULL: Item = Item {
    id: "llm",
    name: "Writing AI (Gemma 4 E4B)",
    file: "gemma-4-E4B-it-Q4_K_M.gguf",
    url: "https://huggingface.co/unsloth/gemma-4-E4B-it-GGUF/resolve/bfc15c382204943c3a8fff0c750b94ae2364d7a3/gemma-4-E4B-it-Q4_K_M.gguf",
    sha256: "85a896a047553e842f25297ee5b031d64ff30147d9c4af17b1e4b394cd1fab87",
    approx_mb: 4600,
    known: &[],
    zip_into: None,
};
const LLM_LIGHT: Item = Item {
    id: "llm",
    name: "Writing AI (Gemma 4 E2B, lighter)",
    file: "gemma-4-E2B-it-Q4_K_M.gguf",
    url: "https://huggingface.co/unsloth/gemma-4-E2B-it-GGUF/resolve/0314792d7f1f7e229411f620751375812bb9faf2/gemma-4-E2B-it-Q4_K_M.gguf",
    sha256: "740185b21d22ceb83a11c3aa62ad5842ef32c70f6096d756bbee85a1e4ec34b8",
    approx_mb: 2900,
    known: &[],
    zip_into: None,
};

/// Bundled `llama-server.exe` shipped next to `seda.exe` (used by the Microsoft Store MSIX build
/// so no executable binaries are ever downloaded at runtime).
pub fn bundled_server() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?.parent()?.join("llama").join("llama-server.exe");
    p.is_file().then_some(p)
}

fn existing(item: &Item) -> Option<PathBuf> {
    if item.id == "server" {
        if let Some(bundled) = bundled_server() {
            return Some(bundled);
        }
    }
    let local = models_dir().join(item.file);
    if local.exists() {
        return Some(local);
    }
    let home = dirs::home_dir()?;
    item.known.iter().map(|k| home.join(k)).find(|p| p.exists())
}

/// Persian gets its fine-tuned model; every other language the multilingual one.
fn speech_item(language: &str) -> &'static Item {
    if language == "fa" { &SPEECH_FA } else { &SPEECH_MULTI }
}

/// Path of the speech model for `language` if it is already on this PC.
pub fn speech_model_for(language: &str) -> Option<String> {
    existing(speech_item(language)).map(|p| p.to_string_lossy().into_owned())
}

fn package(pack: &str, language: &str) -> Vec<&'static Item> {
    let mut items = vec![speech_item(language), &VAD];
    match pack {
        "full" => items.extend([&SERVER, &LLM_FULL]),
        "light" => items.extend([&SERVER, &LLM_LIGHT]),
        _ => {}
    }
    items
}

#[derive(Serialize, Clone)]
pub struct ItemStatus {
    pub id: &'static str,
    pub name: &'static str,
    pub size_mb: u32,
    /// "ready" (found on this PC) | "missing"
    pub state: &'static str,
    pub path: String,
}

pub fn status(pack: &str, language: &str) -> Vec<ItemStatus> {
    package(pack, language)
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

/// Paths to use once everything is present: (speech, llm server, llm model).
pub fn resolved_paths(pack: &str, language: &str) -> (String, String, String) {
    let p = |it: &Item| existing(it).unwrap_or_else(|| models_dir().join(it.file)).to_string_lossy().into_owned();
    let llm = if pack == "light" { &LLM_LIGHT } else { &LLM_FULL };
    (p(speech_item(language)), p(&SERVER), p(llm))
}

/// Make the configured model paths valid on *this* PC: replace any that don't exist with a model
/// found locally. Returns false when the speech model is missing, so setup must run again.
pub fn reconcile(s: &mut crate::settings::Settings) -> bool {
    // settings.json is a plain file: never run or load anything from outside the models folder.
    for (path, engine) in [(&mut s.whisper_model, false), (&mut s.llm_model, false), (&mut s.llm_server, true)] {
        if !path.is_empty() && !is_model_path(path, engine) {
            crate::log::log("ignored a model/engine path outside the models folder");
            path.clear();
        }
    }
    let exists = |p: &str| !p.is_empty() && Path::new(p).exists();
    // The speech model must match the chosen language (Persian model vs multilingual).
    let wanted = speech_item(&s.language).file;
    if !exists(&s.whisper_model) || !s.whisper_model.ends_with(wanted) {
        if let Some(p) = existing(speech_item(&s.language)) {
            s.whisper_model = p.to_string_lossy().into_owned();
        } else {
            s.whisper_model = String::new();
        }
    }
    if let Some(bundled) = bundled_server() {
        // Always prefer the MSIX-bundled llama-server when present so Store upgrades never point
        // at an older sideloaded engine in SedaModels.
        s.llm_server = bundled.to_string_lossy().into_owned();
    } else if !exists(&s.llm_server) {
        if let Some(p) = existing(&SERVER) {
            s.llm_server = p.to_string_lossy().into_owned();
        }
    }
    if !exists(&s.llm_model) {
        if let Some(p) = existing(&LLM_FULL).or_else(|| existing(&LLM_LIGHT)) {
            s.llm_model = p.to_string_lossy().into_owned();
        }
    }
    let writing_ok = !s.cleanup || (exists(&s.llm_server) && exists(&s.llm_model));
    exists(&s.whisper_model) && writing_ok
}

/// True if `path` resides on a genuine local disk drive (rejects UNC paths, device paths,
/// forward-slash UNC variants, and Windows mapped network/SMB drives before any file open).
pub fn is_local_drive_path(path: &str) -> bool {
    use std::path::{Component, Prefix};
    let normalized = path.trim().replace('/', "\\");
    let check = if let Some(rest) = normalized.strip_prefix(r"\\?\") {
        // Allow verbatim local drive paths (`\\?\C:\...`) from canonicalize/MSIX, still reject `\\?\UNC\...`.
        if rest.to_ascii_uppercase().starts_with("UNC\\") {
            return false;
        }
        rest
    } else if normalized.starts_with(r"\\") {
        return false;
    } else {
        normalized.as_str()
    };
    let Some(Component::Prefix(p)) = Path::new(check).components().next() else {
        return false;
    };
    let Prefix::Disk(letter) = p.kind() else {
        return false;
    };
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
        }
        // Reject DRIVE_UNKNOWN (0), DRIVE_NO_ROOT_DIR (1), DRIVE_REMOTE (4), DRIVE_CDROM (5).
        // Permit only DRIVE_REMOVABLE (2), DRIVE_FIXED (3), DRIVE_RAMDISK (6).
        let root: Vec<u16> = format!("{}:\\\0", letter as char).encode_utf16().collect();
        let dtype = unsafe { GetDriveTypeW(root.as_ptr()) };
        matches!(dtype, 2 | 3 | 6)
    }
    #[cfg(not(windows))]
    {
        let _ = letter;
        true
    }
}

/// Validate a model or engine path and return its canonicalized string when allowed.
/// Rejects network/SMB paths, symlinks escaping `models_dir()`, and (in Microsoft Store MSIX
/// builds) any `llm_server` outside the read-only bundled `llama\` folder next to `seda.exe`.
pub fn resolve_model_path(path: &str, engine: bool) -> Option<String> {
    if !is_local_drive_path(path) {
        return None;
    }
    // Reject symlinks/reparse points BEFORE canonicalize() so a symlink pointing to an SMB share
    // cannot trigger an outbound NTLM open or DLL search-order redirection.
    if std::fs::symlink_metadata(path).ok()?.file_type().is_symlink() {
        return None;
    }
    let p = std::fs::canonicalize(path).ok()?;
    let name_ok = !engine || p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("llama-server.exe"));
    if !p.is_file() || !name_ok {
        return None;
    }
    let to_clean = |c: &Path| {
        let s = c.to_string_lossy();
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
    };
    if engine {
        if let Some(bundled_dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("llama"))) {
            if std::fs::canonicalize(bundled_dir).is_ok_and(|root| p.starts_with(&root)) {
                return Some(to_clean(&p));
            }
        }
        // Microsoft Store MSIX builds must ONLY execute the bundled llama-server.exe, never a
        // sideloaded binary in user-writable %LOCALAPPDATA%\SedaModels.
        if crate::update::is_store_managed() {
            return None;
        }
    }
    if std::fs::canonicalize(models_dir()).is_ok_and(|root| p.starts_with(&root)) {
        return Some(to_clean(&p));
    }
    None
}

/// True if path is an existing file inside the models folder (or for the engine, a bundled
/// `llama-server.exe` sitting in `llama\` next to `seda.exe`).
pub fn is_model_path(path: &str, engine: bool) -> bool {
    resolve_model_path(path, engine).is_some()
}

/// Where the voice detector lives (confined to the canonical models folder).
pub fn vad_path(speech_model: &str) -> PathBuf {
    let beside = Path::new(speech_model).with_file_name(VAD.file);
    if beside.exists() && is_model_path(&beside.to_string_lossy(), false) {
        beside
    } else {
        existing(&VAD).unwrap_or_else(|| models_dir().join(VAD.file))
    }
}

// ---------- download ----------

/// Download every missing item of `pack`. `progress(id, done_bytes, total_bytes)`.
pub fn download_missing(pack: &str, language: &str, progress: &dyn Fn(&str, u64, u64)) -> Result<()> {
    CANCEL.store(false, Ordering::SeqCst);
    for it in package(pack, language) {
        if existing(it).is_some() {
            continue;
        }
        if crate::update::is_store_managed() && it.id == "server" {
            bail!("AI engine binary is missing from this Microsoft Store installation — repair or reinstall Seda");
        }
        if it.url.is_empty() {
            bail!("{} has no download source", it.name);
        }
        let dir = models_dir();
        let target = match it.zip_into {
            Some(_) => dir.join(format!("{}.zip", it.id)),
            None => dir.join(it.file),
        };
        crate::log::log(format!("downloading {} from {}", it.name, it.url));
        fetch_and_verify(it.url, &target, it.sha256, &|d, t| progress(it.id, d, t)).with_context(|| format!("Downloading {}", it.name))?;
        if let Some(sub) = it.zip_into {
            unzip(&target, &dir.join(sub))?;
            let _ = std::fs::remove_file(&target);
            if !dir.join(it.file).exists() {
                bail!("{} was not in the downloaded archive", it.file);
            }
        }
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
        .user_agent("Seda/0.4")
        .build()?;
    let mut req = client.get(url);
    if have > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={have}-")); // resume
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
            .is_some_and(|s| s.starts_with(&expected_range_prefix));
    if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT && !resumed {
        // Unexpected Content-Range: restart cleanly from byte 0 rather than appending misaligned bytes.
        let _ = std::fs::remove_file(&part);
        resp = client.get(url).send()?.error_for_status()?;
    }
    let mut done = if resumed { have } else { 0 };
    let expected_total = resp.content_length().map(|n| done.saturating_add(n));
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
            drop(f);
            let _ = std::fs::remove_file(&part);
            bail!("Download exceeded safety size limit");
        }
        f.write_all(&buf[..n])?;
        if last.elapsed() > Duration::from_millis(150) {
            progress(done, total);
            last = Instant::now();
        }
    }
    f.flush()?;
    drop(f);
    progress(done, total);
    if let Some(exp) = expected_total {
        if done != exp {
            bail!("Download incomplete ({done} of {exp} bytes) — try again to resume");
        }
    }
    // Verify SHA-256 on the staged .part file BEFORE moving into place so an unverified file
    // is never visible at `dest` even briefly.
    verify(&part, expected_sha256)?;
    std::fs::rename(&part, dest)?;
    Ok(())
}

/// Refuse a download whose SHA-256 isn't the published one (and delete it, so it's never used).
fn verify(path: &Path, expected: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut hasher)?;
    let got = format!("{:x}", hasher.finalize());
    if !got.eq_ignore_ascii_case(expected) {
        let _ = std::fs::remove_file(path);
        crate::log::log(format!("download check failed for {}: expected {expected}, got {got}", path.display()));
        bail!("The download didn't match its official fingerprint and was deleted. Try again; if it keeps failing, the download source may have been tampered with.");
    }
    Ok(())
}

/// Command-line check of the downloader: fetch + unpack the AI engine into `dir`.
pub fn download_test(dir: &Path) -> Result<()> {
    let zip = dir.join("server.zip");
    fetch_and_verify(SERVER.url, &zip, SERVER.sha256, &|d, t| print!("\r{:.1} / {:.1} MB   ", d as f64 / 1e6, t as f64 / 1e6))?;
    println!();
    println!("fingerprint OK");
    unzip(&zip, &dir.join("llama"))?;
    println!("unpacked: llama-server.exe present = {}", dir.join(SERVER.file).exists());
    Ok(())
}

fn unzip(zip_path: &Path, into: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip_path)?)?;
    // Extract into a sibling staging folder first so a crash mid-unzip can never leave
    // `llama-server.exe` present without its companion Vulkan/GGML DLLs.
    let staging = into.with_file_name(format!("{}.staging", into.file_name().unwrap_or_default().to_string_lossy()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let res = (|| -> Result<()> {
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            if entry.is_dir() {
                continue;
            }
            let Some(rel) = entry.enclosed_name() else { continue };
            // The release zips put files either at the root or in one folder; flatten to `staging`.
            let name = rel.file_name().ok_or_else(|| anyhow!("bad zip entry"))?;
            let mut out = std::fs::File::create(staging.join(name))?;
            std::io::copy(&mut entry, &mut out)?;
        }
        Ok(())
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    let backup = into.with_file_name(format!("{}.old", into.file_name().unwrap_or_default().to_string_lossy()));
    let _ = std::fs::remove_dir_all(&backup);
    let had_old = into.exists();
    if had_old {
        std::fs::rename(into, &backup)?;
    }
    if let Err(e) = std::fs::rename(&staging, into) {
        if had_old {
            let _ = std::fs::rename(&backup, into);
        }
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e.into());
    }
    let _ = std::fs::remove_dir_all(&backup);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_drive_path_accepts_verbatim_and_rejects_unc() {
        assert!(is_local_drive_path(r"C:\Program Files\WindowsApps\Seda\llama\llama-server.exe"));
        assert!(is_local_drive_path(r"\\?\C:\Users\Alex\AppData\Local\SedaModels\llama\llama-server.exe"));
        assert!(!is_local_drive_path(r"\\fileserver\share\llama-server.exe"));
        assert!(!is_local_drive_path(r"\\?\UNC\fileserver\share\llama-server.exe"));
        assert!(!is_local_drive_path(r"//fileserver/share/llama-server.exe"));
    }
}
