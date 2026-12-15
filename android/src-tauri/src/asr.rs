//! Speech-to-text with whisper.cpp on Android ARM64 CPU (FP16 + dotprod) + Silero VAD.
//! Runs on background-priority CPU threads so the phone UI and GPU compositor always stay smooth.
use crate::meeting::{Segment, quietest_cut};
use anyhow::{Result, anyhow};
use parking_lot::Mutex;
use std::time::Duration;
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState, WhisperVadContext,
    WhisperVadContextParams, WhisperVadParams,
};

pub struct Asr {
    #[allow(dead_code)] // Owns the whisper.cpp context backing `state`.
    ctx: WhisperContext,
    vad: Option<Mutex<WhisperVadContext>>,
    /// Single reusable whisper.cpp decode state shared across live and batch call chunks so
    /// mobile RAM stays flat and per-chunk state allocations are eliminated.
    state: Mutex<WhisperState>,
}

const MIN_SPEECH_SECS: f32 = 0.18;
const HALLUCINATIONS: &[&str] = &[
    "thanks for watching", "thank you for watching", "please subscribe", "subscribe to my channel",
    "amara.org", "subtitles by", "captioned by",
    "زیرنویس", "ممنون که تماشا", "مشترک شوید",
    "ευχαριστώ που παρακολουθήσατε", "κάντε εγγραφή", "υπότιτλοι",
    "gracias por ver", "suscríbete", "merci d'avoir regardé", "sous-titres",
    "vielen dank fürs zuschauen", "untertitel", "obrigado por assistir", "grazie per la visione",
    "شكرا للمشاهدة", "اشترك في القناة", "спасибо за просмотр", "izlediğiniz için teşekkürler",
    "ご視聴ありがとうございました", "시청해 주셔서 감사합니다", "字幕", "谢谢观看", "感谢观看", "请订阅",
];
const SOFT_HALLUCINATIONS: &[&str] = &[
    "thank you", "thanks", "bye", "goodbye", "subscribe", "you", "hmm",
    "خداحافظ", "ممنون", "مرسی", "ευχαριστώ", "γεια", "谢谢", "再见",
    "gracias", "merci", "danke", "obrigado", "شكرا",
];
const FALLBACK_BELOW: f32 = 0.50;
const OTHER_FALLBACK_BELOW: f32 = 0.45;
const NO_SPEECH_ABOVE: f32 = 0.78;
const KEEP_ABOVE: f32 = 0.28;
// Shorter chunks (~15 s) keep encoder audio_ctx <= ~830 frames (O(n^2) self-attention is ~25%
// faster than 18 s chunks and ~60% faster than 25 s) while streaming transcript lines sooner.
const MAX_CHUNK_SECS: f32 = 15.0;

impl Asr {
    pub fn load(path: &str) -> Result<Self> {
        if path.is_empty() || !std::path::Path::new(path).exists() {
            return Err(anyhow!("Speech model isn't downloaded yet — run Setup"));
        }
        whisper_rs::install_logging_hooks();
        let mut p = WhisperContextParameters::default();
        // Always use CPU on Android: mobile Vulkan compute queues share the GPU with SurfaceFlinger
        // and can freeze the UI or trip Qualcomm's KGSL GPU watchdog reboot.
        p.use_gpu(false);
        // Flash attention reduces memory traffic on ARM64 CPUs (+15-30% faster Whisper encoder).
        p.flash_attn(true);
        let ctx = WhisperContext::new_with_params(path, p).map_err(|e| anyhow!("Could not load speech model: {e:?}"))?;
        let state = ctx.create_state().map_err(|e| anyhow!("Could not initialize speech state: {e:?}"))?;
        let vad_path = crate::setup::vad_path(path);
        let vad = WhisperVadContext::new(&vad_path.to_string_lossy(), WhisperVadContextParams::default()).ok().map(Mutex::new);
        let fname = std::path::Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path);
        crate::log::log(format!("speech model loaded: {fname} (ARM64 CPU); VAD: {}", if vad.is_some() { "on" } else { "off" }));
        Ok(Self { ctx, vad, state: Mutex::new(state) })
    }

    pub fn pause_cut(&self, audio: &[f32]) -> Option<usize> {
        let vad = self.vad.as_ref()?;
        let rate = crate::audio::RATE as f32;
        if (audio.len() as f32) < rate * 2.5 {
            return None;
        }
        let mut params = WhisperVadParams::new();
        params.set_threshold(0.5);
        params.set_min_speech_duration(200);
        params.set_min_silence_duration(500);
        let segments: Vec<_> = vad.lock().segments_from_samples(params, audio).ok()?.collect();
        let len_s = audio.len() as f32 / rate;
        let done = segments.iter().rev().find(|s| len_s - s.end / 100.0 >= 0.7)?;
        let cut = ((done.end / 100.0 + 0.35) * rate) as usize;
        (cut as f32 >= rate * 1.5 && cut < audio.len()).then_some(cut)
    }

    fn speech_only(&self, audio: &[f32]) -> Option<Vec<f32>> {
        let Some(vad) = &self.vad else { return Some(audio.to_vec()) };
        let mut params = WhisperVadParams::new();
        params.set_threshold(0.28);
        params.set_min_speech_duration(150);
        let segments: Vec<_> = match vad.lock().segments_from_samples(params, audio) {
            Ok(iter) => iter.collect(),
            Err(_) => return Some(audio.to_vec()),
        };
        let rate = crate::audio::RATE as f32;
        let speech: f32 = segments.iter().map(|s| (s.end - s.start) / 100.0).sum();
        if segments.is_empty() || speech < MIN_SPEECH_SECS {
            // Fallback: on quiet phone/speakerphone audio, Silero VAD can miss real speech even
            // when energy is clearly present. Use peak 50 ms window RMS so short quiet remarks pass.
            if crate::audio::peak_window_rms(audio) >= 0.010 {
                return Some(audio.to_vec());
            }
            return None;
        }
        let start = ((((segments[0].start / 100.0) - 0.6).max(0.0) * rate) as usize).min(audio.len());
        let end = ((((segments[segments.len() - 1].end / 100.0) + 0.6) * rate) as usize).min(audio.len());
        Some(audio[start..end.max(start)].to_vec())
    }

    pub fn transcribe(&self, audio: &[f32], language: &str, vocab: &[String]) -> Result<String> {
        let mut state = self.state.lock();
        let mut sticky_en = false;
        self.transcribe_with_state(&mut state, audio, language, vocab, "", &mut sticky_en)
    }

    fn transcribe_with_state(
        &self,
        state: &mut WhisperState,
        audio: &[f32],
        language: &str,
        vocab: &[String],
        context_hint: &str,
        sticky_en: &mut bool,
    ) -> Result<String> {
        let Some(trimmed) = self.speech_only(audio) else { return Ok(String::new()) };
        let audio = &trimmed[..];
        let best = if language == "en" || language == "auto" {
            self.decode_with_state(state, audio, language, vocab, context_hint)?
        } else if language == "fa" {
            if *sticky_en {
                // Previous chunk was clearly English: try English first to skip the redundant Farsi
                // pass (2x faster on English calls), falling back immediately if the speaker switches.
                let en = self.decode_with_state(state, audio, "en", vocab, context_hint)?;
                if en.conf >= 0.60 && latin_fraction(&en.text) >= 0.70 && !looping(&en.text) && en.no_speech <= 0.72 {
                    en
                } else {
                    let primary = self.decode_with_state(state, audio, "fa", vocab, context_hint)?;
                    if primary.conf >= FALLBACK_BELOW && looks_like_persian(&primary.text) {
                        *sticky_en = false;
                        primary
                    } else {
                        let chosen = prefer_english(primary, en);
                        *sticky_en = latin_fraction(&chosen.text) >= 0.75 && chosen.conf >= 0.65;
                        chosen
                    }
                }
            } else {
                let first = self.decode_with_state(state, audio, "fa", vocab, context_hint)?;
                let confident_persian = first.conf >= FALLBACK_BELOW
                    && looks_like_persian(&first.text)
                    && !looping(&first.text)
                    && first.no_speech <= 0.72;
                if confident_persian {
                    first
                } else {
                    let en = self.decode_with_state(state, audio, "en", vocab, context_hint)?;
                    let chosen = prefer_english(first, en);
                    if latin_fraction(&chosen.text) >= 0.75 && chosen.conf >= 0.65 {
                        *sticky_en = true;
                    }
                    chosen
                }
            }
        } else {
            let first = self.decode_with_state(state, audio, language, vocab, context_hint)?;
            let has_native = native_script_fraction(language, &first.text) >= 0.25;
            // Skip the expensive 2nd English decode whenever the requested language produced
            // usable text — 2x faster on Greek, Chinese, Spanish, and other multilingual calls.
            if (first.conf >= OTHER_FALLBACK_BELOW || has_native && first.conf >= 0.35)
                && !first.text.trim().is_empty()
                && !looping(&first.text)
            {
                first
            } else {
                let en = self.decode_with_state(state, audio, "en", vocab, context_hint)?;
                prefer_english_other(language, first, en)
            }
        };
        if looping(&best.text) {
            crate::log::log("asr: dropped looping text");
            return Ok(String::new());
        }
        if best.no_speech > NO_SPEECH_ABOVE || best.conf < KEEP_ABOVE {
            crate::log::log(format!("asr: dropped low-conf chunk (conf={:.2}, no_speech={:.2}, len={})", best.conf, best.no_speech, best.text.len()));
            return Ok(String::new());
        }
        Ok(best.text)
    }

    /// Transcribe an entire recorded/imported call WAV into timestamped segments, splitting on
    /// VAD pauses (<= 18 s) or quietest energy valleys and calling `on_progress(done_frac, seg)`.
    /// Reuses a single `WhisperState` across all chunks to avoid repeated encoder/KV reallocations.
    pub fn transcribe_recording(
        &self,
        samples: &[f32],
        language: &str,
        vocab: &[String],
        speaker: &str,
        apply_fixes: impl Fn(&str) -> String,
        mut on_progress: impl FnMut(f32, Option<&Segment>),
    ) -> Result<Vec<Segment>> {
        let mut state = self.state.lock();
        let rate = crate::audio::RATE as usize;
        let max = (MAX_CHUNK_SECS * rate as f32) as usize;
        let total = samples.len().max(1);
        let mut pos = 0usize;
        let mut out = Vec::new();
        let mut sticky_en = false;
        let mut prev_tail = String::new();
        let mut chunk_errors = 0usize;
        let mut last_err: Option<anyhow::Error> = None;
        while pos < samples.len() {
            let remaining = samples.len() - pos;
            let cut = if remaining <= max {
                remaining
            } else {
                self.pause_cut(&samples[pos..pos + max])
                    .unwrap_or_else(|| quietest_cut(&samples[pos..pos + max], rate))
                    .max(rate)
                    .min(remaining)
            };
            let chunk = &samples[pos..pos + cut];
            let start = pos as f32 / rate as f32;
            let end = (pos + cut) as f32 / rate as f32;
            pos += cut;
            let frac = (pos as f32 / total as f32).min(1.0);
            if crate::audio::peak_window_rms(chunk) > 0.0025 {
                match self.transcribe_with_state(&mut state, chunk, language, vocab, &prev_tail, &mut sticky_en) {
                    Ok(raw) => {
                        let text = apply_fixes(raw.trim());
                        if !text.trim().is_empty() {
                            prev_tail = text.clone();
                            let seg = Segment { who: speaker.to_string(), start, end, text };
                            on_progress(frac, Some(&seg));
                            out.push(seg);
                            if pos < samples.len() {
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            continue;
                        }
                    }
                    Err(e) => {
                        chunk_errors += 1;
                        crate::log::log(format!("asr: chunk at {start:.1}s failed: {e:#}"));
                        last_err = Some(e);
                    }
                }
            }
            on_progress(frac, None);
        }
        if out.is_empty() && chunk_errors > 0 {
            if let Some(err) = last_err {
                return Err(err);
            }
        }
        Ok(out)
    }

    fn decode_with_state(&self, state: &mut WhisperState, audio: &[f32], language: &str, vocab: &[String], context_hint: &str) -> Result<Decoded> {
        let secs = audio.len() as f32 / crate::audio::RATE as f32;
        let strategy = SamplingStrategy::Greedy { best_of: 1 };
        let mut params = FullParams::new(strategy);
        let lang = if language == "auto" { None } else { Some(language) };
        params.set_language(lang);
        // On 8-core ARM big.LITTLE phones (1 Prime + 3 Perf + 4 Efficiency), 4 threads stay on the
        // fast cores without stalling behind efficiency cores at OpenMP/ggml barriers (~30% faster & cooler).
        let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        let threads = cpus.min(4).max(2) as i32;
        params.set_n_threads(threads);
        params.set_translate(false);
        params.set_no_context(true);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_special(false);
        params.set_print_timestamps(false);
        params.set_suppress_blank(true);
        params.set_temperature_inc(0.0);
        params.set_max_tokens((secs * 12.0) as i32 + 32);
        if secs < 28.0 {
            let min_ctx = if lang.is_none() { 320 } else { 224 };
            params.set_audio_ctx(((secs * 50.0) as i32 + 60).clamp(min_ctx, 1500));
        }
        let prompt = build_initial_prompt(language, vocab, context_hint);
        if !prompt.is_empty() {
            params.set_initial_prompt(&prompt);
        }

        let mut buf = audio.to_vec();
        if buf.len() < crate::audio::RATE as usize {
            buf.resize(crate::audio::RATE as usize, 0.0);
        }
        state.full(params, &buf).map_err(|e| anyhow!("Transcription failed: {e:?}"))?;
        let (mut sum, mut n) = (0.0f32, 0u32);
        let mut parts = Vec::new();
        let mut min_no_speech: Option<f32> = None;
        for seg in state.as_iter() {
            let seg_text = seg.to_string();
            let p_no_speech = seg.no_speech_probability();
            if !seg_text.trim().is_empty() {
                min_no_speech = Some(min_no_speech.map_or(p_no_speech, |m| m.min(p_no_speech)));
            }
            parts.push(seg_text);
            for i in 0..seg.n_tokens() {
                if let Some(tok) = seg.get_token(i) {
                    let special = tok.to_str_lossy().map(|s| s.starts_with("[_") || s.starts_with("<|")).unwrap_or(true);
                    if !special {
                        sum += tok.token_probability();
                        n += 1;
                    }
                }
            }
        }
        let no_speech = min_no_speech.unwrap_or(1.0);
        let conf = if n == 0 { 0.0 } else { sum / n as f32 };
        let text = parts.join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
        let text = collapse_repeats(&text);
        if is_hallucination(&text, conf, no_speech) || is_prompt_echo(&text, &prompt, conf, no_speech) {
            return Ok(Decoded { text: String::new(), conf: 0.0, no_speech: 1.0 });
        }
        Ok(Decoded { text, conf, no_speech })
    }
}

/// Bounded initial prompt combining personal vocabulary with the tail of the previous chunk
/// so accents, names, and domain terms carry smoothly across 15 s boundaries.
pub(crate) fn build_initial_prompt(language: &str, vocab: &[String], context_hint: &str) -> String {
    let sep = if language == "fa" || language == "ar" || language == "ur" { "، " } else { ", " };
    let mut vocab_part = String::new();
    for term in vocab.iter().take(28) {
        let t = term.trim();
        if t.is_empty() {
            continue;
        }
        if !vocab_part.is_empty() && vocab_part.chars().count() + sep.len() + t.chars().count() > 220 {
            break;
        }
        if !vocab_part.is_empty() {
            vocab_part.push_str(sep);
        }
        vocab_part.push_str(t);
    }
    let hint_clean: String = context_hint.split_whitespace().collect::<Vec<_>>().join(" ");
    let hint_tail = if hint_clean.chars().count() > 140 {
        let skip = hint_clean.chars().count() - 140;
        let tail: String = hint_clean.chars().skip(skip).collect();
        tail.split_once(' ').map(|(_, rest)| rest.to_string()).unwrap_or(tail)
    } else {
        hint_clean
    };
    match (vocab_part.is_empty(), hint_tail.is_empty()) {
        (true, true) => String::new(),
        (false, true) => vocab_part,
        (true, false) => hint_tail,
        (false, false) => format!("{vocab_part}. {hint_tail}"),
    }
}

fn is_prompt_echo(text: &str, prompt: &str, conf: f32, no_speech: f32) -> bool {
    if prompt.is_empty() || text.is_empty() || (conf >= 0.72 && no_speech < 0.35) {
        return false;
    }
    let words_of = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_alphanumeric() && c != '\u{200c}')
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let tw = words_of(text);
    // Require >= 3 words AND a contiguous run matching the prompt so normal 1-2 word speech
    // mentioning a user's vocab term ("Seda", "Kubernetes") is never dropped.
    if tw.len() < 3 || tw.len() > 24 {
        return false;
    }
    let pw = words_of(prompt);
    if pw.len() < 3 {
        return false;
    }
    let has_contiguous = tw.windows(3).any(|win| pw.windows(3).any(|p| p == win));
    if !has_contiguous {
        return false;
    }
    let hits = tw.iter().filter(|w| pw.contains(w)).count();
    hits * 10 >= tw.len() * 8
}

fn is_hallucination(text: &str, conf: f32, no_speech: f32) -> bool {
    let lower = text.to_lowercase();
    if HALLUCINATIONS.iter().any(|h| lower.contains(h)) && text.chars().count() < 80 {
        return true;
    }
    let clean = lower.trim_matches(|c: char| !c.is_alphanumeric() && c != '\u{200c}');
    if !clean.is_empty() && SOFT_HALLUCINATIONS.contains(&clean) && (no_speech > 0.35 || conf < 0.78) {
        return true;
    }
    false
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}')
}

fn looks_like_persian(text: &str) -> bool {
    const MARKERS: &[&str] = &[
        "سلام", "ممنون", "متشکرم", "باشه", "باشد", "بله", "آره", "اره",
        "هست", "هستم", "هستند", "است", "این", "برای", "ولی", "اگر", "باید",
        "داریم", "داره", "دارد", "جلسه", "فردا", "دیروز", "الان", "حالا",
        "چون", "چرا", "چطور", "کجا", "همین", "همان",
    ];
    let mut hits = 0usize;
    let mut verb = false;
    for word in text.split(|c: char| !c.is_alphanumeric() && c != '\u{200c}') {
        if word.is_empty() {
            continue;
        }
        if word.starts_with("می‌") || word.starts_with("نمی‌") || word.starts_with("نمی") || (word.starts_with("می") && word.chars().count() > 3) {
            verb = true;
        }
        if MARKERS.contains(&word) {
            hits += 1;
        }
    }
    verb || hits >= 2
}

fn latin_fraction(text: &str) -> f32 {
    let (mut latin, mut letters) = (0.0f32, 0.0f32);
    for c in text.chars() {
        if c.is_ascii_alphabetic() {
            latin += 1.0;
            letters += 1.0;
        } else if c.is_alphabetic() {
            letters += 1.0;
        }
    }
    if letters == 0.0 { 0.0 } else { latin / letters }
}

fn prefer_english(primary: Decoded, en: Decoded) -> Decoded {
    if en.text.trim().is_empty() || looping(&en.text) || en.conf < KEEP_ABOVE {
        return primary;
    }
    if latin_fraction(&en.text) >= 0.5 && en.conf + 0.12 >= primary.conf {
        return en;
    }
    if en.conf > primary.conf { en } else { primary }
}

fn is_native_script_char(language: &str, c: char) -> bool {
    match language {
        "el" => matches!(c, '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}'),
        "zh" => matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}'),
        "ja" => matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{9FFF}'),
        "ko" => matches!(c, '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}'),
        "ar" | "fa" | "ur" => matches!(c, '\u{0600}'..='\u{06FF}' | '\u{0750}'..='\u{077F}'),
        "ru" | "uk" => matches!(c, '\u{0400}'..='\u{04FF}'),
        "he" => matches!(c, '\u{0590}'..='\u{05FF}'),
        "hi" => matches!(c, '\u{0900}'..='\u{097F}'),
        "th" => matches!(c, '\u{0E00}'..='\u{0E7F}'),
        "bn" => matches!(c, '\u{0980}'..='\u{09FF}'),
        _ => false,
    }
}

fn native_script_fraction(language: &str, text: &str) -> f32 {
    let (mut native, mut letters) = (0.0f32, 0.0f32);
    for c in text.chars() {
        if c.is_alphabetic() {
            letters += 1.0;
            if is_native_script_char(language, c) {
                native += 1.0;
            }
        }
    }
    if letters == 0.0 { 0.0 } else { native / letters }
}

fn prefer_english_other(language: &str, primary: Decoded, en: Decoded) -> Decoded {
    if en.text.trim().is_empty() || looping(&en.text) || en.conf < KEEP_ABOVE {
        return primary;
    }
    if primary.text.trim().is_empty() || looping(&primary.text) || primary.conf < KEEP_ABOVE {
        return en;
    }
    let non_latin = matches!(language, "ar" | "zh" | "ja" | "hi" | "ru" | "ko" | "uk" | "ur" | "he" | "el" | "th" | "bn");
    if non_latin {
        let native = native_script_fraction(language, &primary.text);
        if native >= 0.25 && primary.conf >= 0.35 {
            return primary;
        }
        if latin_fraction(&en.text) >= 0.5 && en.conf > primary.conf + 0.14 {
            return en;
        }
    } else if en.conf > primary.conf + 0.14 {
        return en;
    }
    primary
}

fn looping(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() >= 8 {
        let mut uniq = words.clone();
        uniq.sort_unstable();
        uniq.dedup();
        if uniq.len() * 4 < words.len() {
            return true;
        }
    }
    let chars: Vec<char> = text.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() < 24 {
        return false;
    }
    let mut tri: Vec<&[char]> = chars.windows(3).collect();
    let total = tri.len();
    tri.sort_unstable();
    tri.dedup();
    tri.len() * 4 < total
}

fn collapse_repeats(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::with_capacity(c.len());
    let mut i = 0;
    'next: while i < c.len() {
        for unit in 2..=24 {
            if i + 2 * unit > c.len() {
                break;
            }
            let mut reps = 1;
            while i + (reps + 1) * unit <= c.len() && c[i..i + unit] == c[i + reps * unit..i + (reps + 1) * unit] {
                reps += 1;
            }
            let cjk_clause = unit >= 4 && c[i..i + unit].iter().any(|ch| is_cjk(*ch));
            let min_reps = if cjk_clause { 2 } else if unit <= 12 { 4 } else { usize::MAX };
            if reps >= min_reps {
                out.extend_from_slice(&c[i..i + unit]);
                i += reps * unit;
                continue 'next;
            }
        }
        out.push(c[i]);
        i += 1;
    }
    let char_clean: String = out.into_iter().collect();
    collapse_phrase_repeats(&char_clean)
}

fn norm_word(w: &str) -> String {
    w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\u{200c}').to_lowercase()
}

fn has_terminal_punct(w: &str) -> bool {
    w.ends_with(['.', '!', '?', '؟', ';', '。', '！', '？'])
}

fn collapse_phrase_repeats(text: &str) -> String {
    let mut words: Vec<String> = text.split_whitespace().map(str::to_string).collect();
    if words.len() < 3 {
        return text.to_string();
    }
    for _pass in 0..3 {
        let norms: Vec<String> = words.iter().map(|w| norm_word(w)).collect();
        let n = words.len();
        let mut out: Vec<String> = Vec::with_capacity(n);
        let mut i = 0usize;
        let mut changed = false;
        'walk: while i < n {
            let max_len = ((n - i) / 2).min(32);
            for len in 1..=max_len {
                if norms[i..i + len].iter().all(String::is_empty) {
                    continue;
                }
                let mut reps = 1usize;
                while i + (reps + 1) * len <= n && norms[i..i + len] == norms[i + reps * len..i + (reps + 1) * len] {
                    reps += 1;
                }
                let min_reps = if len >= 3 { 2 } else { 3 };
                if reps >= min_reps {
                    let last_idx = i + reps * len - 1;
                    for k in 0..len {
                        if k + 1 == len && !has_terminal_punct(&words[i + k]) && has_terminal_punct(&words[last_idx]) {
                            out.push(words[last_idx].clone());
                        } else {
                            out.push(words[i + k].clone());
                        }
                    }
                    let mut next_i = i + reps * len;
                    let tail = n - next_i;
                    if len >= 4 && tail >= 3 && tail < len && norms[next_i..n] == norms[i..i + tail] {
                        next_i = n;
                    }
                    i = next_i;
                    changed = true;
                    continue 'walk;
                }
            }
            out.push(words[i].clone());
            i += 1;
        }
        words = out;
        if !changed {
            break;
        }
    }
    words.join(" ")
}

pub struct Decoded {
    pub text: String,
    pub conf: f32,
    pub no_speech: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persian_and_loop_heuristics() {
        assert!(looks_like_persian("سلام فردا جلسه داریم"));
        assert!(!looks_like_persian("hello tomorrow we have a meeting"));
        assert!(looping("hello hello hello hello hello hello hello hello"));
        assert!(!looping("we should ship the update tomorrow after testing"));
        assert_eq!(collapse_repeats("ab ab ab ab ab ok"), "ab ok");
        assert_eq!(
            collapse_repeats("Let me know if I can help with anything though Let me know if I can help with anything though Let me know if I can help with anything though."),
            "Let me know if I can help with anything though."
        );
        assert_eq!(collapse_repeats("that is very very good"), "that is very very good");
        assert_eq!(collapse_repeats("we should we should we should go"), "we should go");

        // Native-script protection: Greek & Chinese must never be overwritten by higher English score.
        let el = Decoded { text: "Καλημέρα σε όλους".into(), conf: 0.52, no_speech: 0.1 };
        let en = Decoded { text: "Good morning everyone".into(), conf: 0.85, no_speech: 0.1 };
        assert_eq!(prefer_english_other("el", el, en).text, "Καλημέρα σε όλους");

        let zh = Decoded { text: "我们明天开会".into(), conf: 0.50, no_speech: 0.1 };
        let en2 = Decoded { text: "We meet tomorrow".into(), conf: 0.88, no_speech: 0.1 };
        assert_eq!(prefer_english_other("zh", zh, en2).text, "我们明天开会");

        // Prompt echo guard rejects parroted vocab on uncertain audio while allowing confident speech.
        let prompt = build_initial_prompt("en", &["Seda".into(), "Node.js".into()], "previous sentence");
        assert!(is_prompt_echo("Seda Node js", &prompt, 0.45, 0.5));
        assert!(!is_prompt_echo("Seda Node js", &prompt, 0.90, 0.05));
    }

    /// Local integration test: verifies live SQLite streaming persistence on CPU with `ggml-small-q5_1.bin`.
    #[test]
    #[ignore]
    fn local_cpu_fast_model_and_live_streaming() {
        let model = std::env::var("SEDA_TEST_MODEL").expect("set SEDA_TEST_MODEL");
        let wav_path = std::env::var("SEDA_TEST_WAV").expect("set SEDA_TEST_WAV");
        let samples = crate::audio::load_wav(&wav_path).expect("load wav");
        let dur = samples.len() as f32 / crate::audio::RATE as f32;

        let store = crate::store::Store::from_connection(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        let meeting_id = store.begin_meeting("2026-11-23T22:00:00Z");

        let asr = Asr::load(&model).expect("CPU load");
        let mut live_segs: Vec<Segment> = Vec::new();
        let mut mid_flight_persisted = false;
        let t0 = std::time::Instant::now();
        let segs = asr
            .transcribe_recording(&samples, "auto", &[], "Call", |s| s.to_string(), |frac, seg| {
                if let Some(seg) = seg {
                    live_segs.push(seg.clone());
                    let json = serde_json::to_string(&live_segs).unwrap();
                    store.update_meeting_recording(meeting_id, dur as f64, &json, "");
                    let saved = store.meeting(meeting_id).unwrap();
                    let persisted: Vec<Segment> = serde_json::from_str(&saved.transcript).unwrap();
                    assert_eq!(persisted.len(), live_segs.len());
                    println!(
                        "  [LIVE CPU {:.0}% @ {:.2}s] DB has {} segs -> {:?}",
                        frac * 100.0,
                        t0.elapsed().as_secs_f32(),
                        persisted.len(),
                        seg.text
                    );
                    if frac < 0.99 && !persisted.is_empty() {
                        mid_flight_persisted = true;
                    }
                }
            })
            .expect("transcribe_recording");
        println!("Total CPU: {:.2}s for {:.1}s audio, {} segments", t0.elapsed().as_secs_f32(), dur, segs.len());
        assert!(!segs.is_empty());
        assert!(mid_flight_persisted, "expected segment saved to SQLite before 100% completion");
    }
}
