//! Speech-to-text with whisper.cpp (Vulkan). Settings come from the bake-off:
//! language fixed (auto-detect breaks with a trimmed window), audio_ctx = clip length + 5 s.
use anyhow::{Result, anyhow};
use parking_lot::Mutex;
use std::time::{Duration, Instant};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState, WhisperVadContext, WhisperVadContextParams,
    WhisperVadParams,
};

pub struct Asr {
    ctx: WhisperContext,
    /// Running on the graphics card. On CPU we use greedy decoding; on GPU we also retry low-confidence
    /// accented or noisy clips with beam search.
    pub gpu: bool,
    /// Silero voice-activity detector, if its model sits next to the speech model.
    vad: Option<Mutex<WhisperVadContext>>,
    /// Reusable greedy decode state kept warm while actively dictating/in a meeting (0 ms per-clip
    /// alloc overhead) and evicted after idle (`evict_idle_state`) to free ~900 MB of RAM/VRAM.
    state: Mutex<Option<(WhisperState, Instant)>>,
}

/// Less real speech than this (after the detector) is treated as "nothing said".
/// Low enough to keep crisp one-word replies ("Yes", "OK", "بله", "Sí") and quiet call interjections.
const MIN_SPEECH_SECS: f32 = 0.16;

/// Unconditional Whisper watermark / caption hallucinations on silence or noise (multilingual).
const HALLUCINATIONS: &[&str] = &[
    "thanks for watching", "thank you for watching", "please subscribe", "subscribe to my channel",
    "amara.org", "subtitles by", "captioned by",
    "زیرنویس", "ممنون که تماشا", "مشترک شوید",
    "gracias por ver", "suscríbete", "merci d'avoir regardé", "sous-titres",
    "vielen dank fürs zuschauen", "untertitel", "obrigado por assistir", "grazie per la visione",
    "شكرا للمشاهدة", "اشترك في القناة", "спасибо за просмотр", "izlediğiniz için teşekkürler",
    "ευχαριστώ που παρακολουθήσατε", "ευχαριστούμε που παρακολουθήσατε", "κάντε εγγραφή", "υπότιτλοι", "υποτιτλισμός",
    "感谢观看", "谢谢观看", "谢谢收看", "请订阅", "订阅我的频道", "字幕由", "字幕制作",
    "ご視聴ありがとうございました", "시청해 주셔서 감사합니다", "字幕",
];

/// Short standalone phrases Whisper often hallucinates on silence/noise, but which can also be real
/// speech — only drop when the entire utterance matches AND confidence is weak or no_speech is elevated.
const SOFT_HALLUCINATIONS: &[&str] = &[
    "thank you", "thanks", "bye", "goodbye", "subscribe", "you", "hmm",
    "خداحافظ", "ممنون", "مرسی", "gracias", "merci", "danke", "obrigado", "شكرا",
    "ευχαριστώ", "αντίο", "γεια", "谢谢", "再见", "拜拜", "嗯",
];

/// Below this Farsi-decode confidence, also try English. Real Persian text already passes
/// `looks_like_persian()`, so 0.82 avoids redundant 2nd English passes on normal accented Farsi
/// while pure English spoken into the Persian model still falls back via `!looks_like_persian()`.
const FALLBACK_BELOW: f32 = 0.82;
/// Below this confidence on other non-English languages, also check English for code-switching.
const OTHER_FALLBACK_BELOW: f32 = 0.72;
/// Below this confidence on GPU, run a fast beam-search rescue pass (`beam_size = 2`).
/// Keeps normal accented speech on the single fast greedy pass while still rescuing garbled clips.
const BEAM_RESCUE_BELOW: f32 = 0.70;
/// On CPU-only machines, still rescue very uncertain clips with a lightweight beam_size = 2 pass.
const CPU_BEAM_RESCUE_BELOW: f32 = 0.65;
/// Coupled noise filter: allows heavily accented speech (low no_speech + moderate conf) while
/// still rejecting background noise and silence hallucinations.
const NO_SPEECH_HARD: f32 = 0.78;
const CONF_HARD: f32 = 0.30;
const NO_SPEECH_SOFT: f32 = 0.48;
const CONF_SOFT: f32 = 0.52;
const KEEP_ABOVE: f32 = 0.48;

impl Asr {
    pub fn load(path: &str, gpu: bool) -> Result<Self> {
        if path.is_empty() || !std::path::Path::new(path).exists() {
            return Err(anyhow!("Speech model isn't downloaded yet — run Setup (Settings → Advanced)"));
        }
        whisper_rs::install_logging_hooks(); // routes whisper.cpp's very chatty log away from stderr
        let mut p = WhisperContextParameters::default();
        p.use_gpu(gpu);
        // Flash attention stays off: on an AMD Radeon 680M it was slower and less accurate.
        p.flash_attn(false);
        let ctx = WhisperContext::new_with_params(path, p).map_err(|e| anyhow!("Could not load speech model: {e:?}"))?;
        let vad_path = crate::setup::vad_path(path);
        let vad = WhisperVadContext::new(&vad_path.to_string_lossy(), WhisperVadContextParams::default()).ok().map(Mutex::new);
        crate::log::log(format!(
            "speech model loaded on {}; voice detector: {}",
            if gpu { "GPU" } else { "CPU" },
            if vad.is_some() { "on" } else { "missing, noise filter weaker" }
        ));
        Ok(Self { ctx, gpu, vad, state: Mutex::new(None) })
    }

    /// Release the cached `WhisperState` (~900 MB of Vulkan/CPU buffers) once Seda has been idle
    /// for at least `max_idle`. Next dictation recreates it transparently.
    pub fn evict_idle_state(&self, max_idle: Duration) -> bool {
        let Some(mut guard) = self.state.try_lock() else {
            return false;
        };
        if let Some((_, last_used)) = guard.as_ref() {
            if last_used.elapsed() >= max_idle {
                *guard = None;
                return true;
            }
        }
        false
    }

    /// Runs a real 1-second silent decode bypassing VAD so Vulkan compiles its shaders on startup
    /// (and any GPU driver crash triggers CPU fallback right away instead of on the first dictation),
    /// then drops the temporary state so idle RAM stays minimal until the user starts talking.
    pub fn warmup(&self, language: &str) -> Result<()> {
        let lang = if language.is_empty() { "auto" } else { language };
        let silence = vec![0.0f32; crate::audio::RATE as usize];
        let _ = self.decode(&silence, lang, &[], "", 0)?;
        *self.state.lock() = None;
        Ok(())
    }

    /// For transcribing while you talk: if `audio` contains finished speech followed by a pause of
    /// at least 0.7 s, return the sample index just after that pause, so everything before it can
    /// be transcribed now. None while you're mid-sentence (or there's too little audio yet).
    pub fn pause_cut(&self, audio: &[f32]) -> Option<usize> {
        self.pause_cut_tuned(audio, 2.5, 0.7, 0.35, 1.5, 500)
    }

    /// Balanced low-latency pause cut for live meetings: cuts once a 0.60 s pause follows >= 2.0 s
    /// of speech so live bubbles still appear within ~2–3 s without slicing VoIP/phone sentences
    /// into tiny 1-second fragments that cause Whisper hallucinations.
    pub fn pause_cut_meeting(&self, audio: &[f32]) -> Option<usize> {
        self.pause_cut_tuned(audio, 2.0, 0.60, 0.30, 1.5, 420)
    }

    fn pause_cut_tuned(
        &self,
        audio: &[f32],
        min_audio_s: f32,
        min_tail_pause_s: f32,
        pad_after_s: f32,
        min_cut_s: f32,
        min_silence_ms: i32,
    ) -> Option<usize> {
        let vad = self.vad.as_ref()?;
        let rate = crate::audio::RATE as f32;
        if (audio.len() as f32) < rate * min_audio_s {
            return None;
        }
        // Fast tail-energy skip: if the speaker is clearly talking in the trailing window, a pause
        // cannot exist yet — skip normalizing & running Silero VAD on the full buffer.
        let tail_samples = ((min_tail_pause_s - 0.1).max(0.3) * rate) as usize;
        if audio.len() > tail_samples && crate::audio::rms(&audio[audio.len() - tail_samples..]) > 0.025 {
            return None;
        }
        let norm = crate::audio::normalize_for_asr(audio);
        let mut params = WhisperVadParams::new();
        params.set_threshold(0.38);
        params.set_min_speech_duration(120);
        params.set_min_silence_duration(min_silence_ms);
        let segments: Vec<_> = vad.lock().segments_from_samples(params, &norm).ok()?.collect();
        let len_s = audio.len() as f32 / rate;
        // Last segment that ended well before "now" (the speaker paused after it).
        let done = segments.iter().rev().find(|s| len_s - s.end / 100.0 >= min_tail_pause_s)?;
        let cut = ((done.end / 100.0 + pad_after_s) * rate) as usize;
        (cut as f32 >= rate * min_cut_s && cut < audio.len()).then_some(cut)
    }

    /// Cut the clip down to where someone is actually talking (keeping pauses in between).
    /// None = no real speech, e.g. only room noise, a click, or breathing.
    fn speech_only(&self, audio: &[f32]) -> Option<Vec<f32>> {
        let Some(vad) = &self.vad else { return Some(audio.to_vec()) };
        let mut params = WhisperVadParams::new();
        // 0.32 keeps soft-spoken accents and compressed VoIP meeting voices without clipping onsets;
        // real room noise is still filtered by `is_noise` and `is_hallucination`.
        params.set_threshold(0.32);
        params.set_min_speech_duration(100);
        let segments: Vec<_> = vad.lock().segments_from_samples(params, audio).ok()?.collect();
        let rate = crate::audio::RATE as f32;
        let speech: f32 = segments.iter().map(|s| (s.end - s.start) / 100.0).sum();
        if segments.is_empty() || speech < MIN_SPEECH_SECS {
            crate::log::log(format!("voice detector: no speech ({speech:.2}s)"));
            return None;
        }
        // Timestamps are centiseconds. Only trim long silence: a tight cut measurably hurt
        // accuracy (Whisper uses the quiet lead-in), so keep 0.6 s on both sides.
        let start = (((segments[0].start / 100.0) - 0.6).max(0.0) * rate) as usize;
        let end = ((((segments[segments.len() - 1].end / 100.0) + 0.6) * rate) as usize).min(audio.len());
        Some(audio[start..end.max(start)].to_vec())
    }

    /// Transcribe audio without extra conversational context.
    pub fn transcribe(&self, audio: &[f32], language: &str, vocab: &[String]) -> Result<String> {
        Ok(self.transcribe_with_context(audio, language, vocab, "")?.text)
    }

    /// Every explicit language also tolerates English code-switching: decode in the chosen language
    /// first, and only check English when Whisper looks unsure (or when Persian decoded English
    /// phonetically in Persian script). Uncertain clips get a beam-search rescue pass to improve
    /// accuracy on accents, distant meeting speakers, and technical terms. `context_hint` supplies
    /// recent conversation or topic text to prime Whisper's decoder cleanly.
    pub fn transcribe_with_context(&self, audio: &[f32], language: &str, vocab: &[String], context_hint: &str) -> Result<Transcript> {
        let norm = crate::audio::normalize_for_asr(audio);
        let Some(trimmed) = self.speech_only(&norm) else {
            return Ok(Transcript { text: String::new(), conf: 1.0 });
        };
        let audio = &trimmed[..];
        let (mut best, best_lang) = if language == "en" || language == "auto" {
            (self.decode(audio, language, vocab, context_hint, 0)?, language)
        } else if language == "fa" {
            let first = self.decode(audio, "fa", vocab, context_hint, 0)?;
            // A confident decode that is actually Persian skips the second pass.
            // English spoken into the Persian model is confident too, but it is not Persian
            // (یس، فرسی): decode that again as English.
            let confident_persian = first.conf >= FALLBACK_BELOW && !looping(&first.text) && looks_like_persian(&first.text);
            if confident_persian {
                (first, "fa")
            } else {
                let en = self.decode(audio, "en", vocab, context_hint, 0)?;
                let (picked, switched) = prefer_english_fa(first, en);
                (picked, if switched { "en" } else { "fa" })
            }
        } else {
            let first = self.decode(audio, language, vocab, context_hint, 0)?;
            if first.conf >= OTHER_FALLBACK_BELOW && !first.text.trim().is_empty() && !looping(&first.text) {
                (first, language)
            } else {
                let en = self.decode(audio, "en", vocab, context_hint, 0)?;
                let (picked, switched) = prefer_english_other(language, first, en);
                (picked, if switched { "en" } else { language })
            }
        };

        // Accent & meeting-speaker rescue: when greedy decode is genuinely uncertain, empty on real
        // speech, or looped, retry with fast beam_size = 2 (keeps latency tight & avoids 4x KV bloat).
        let rescue_threshold = if self.gpu { BEAM_RESCUE_BELOW } else { CPU_BEAM_RESCUE_BELOW };
        let rescue_beams = 2;
        if best.conf < rescue_threshold
            || looping(&best.text)
            || (best.text.trim().is_empty() && best.no_speech < 0.65)
        {
            if let Ok(beam) = self.decode(audio, best_lang, vocab, context_hint, rescue_beams) {
                if !beam.text.trim().is_empty()
                    && !looping(&beam.text)
                    && (best.text.trim().is_empty()
                        || looping(&best.text)
                        || (beam.conf >= best.conf - 0.01 && beam.no_speech <= best.no_speech + 0.05))
                {
                    crate::log::log(format!(
                        "beam-{rescue_beams} rescue ({best_lang}): conf {:.2} -> {:.2}",
                        best.conf, beam.conf
                    ));
                    best = beam;
                }
            }
        }

        if looping(&best.text) {
            crate::log::log("dropped as noise: decoder looped");
            return Ok(Transcript { text: String::new(), conf: 0.0 });
        }
        if is_noise(&best) {
            crate::log::log(format!("dropped as noise: conf {:.2}, no_speech {:.2}", best.conf, best.no_speech));
            return Ok(Transcript { text: String::new(), conf: 0.0 });
        }
        Ok(Transcript { text: best.text, conf: best.conf })
    }

    /// Both decodes with their scores, for the self-test.
    pub fn scores(&self, audio: &[f32]) -> Result<[Decoded; 2]> {
        Ok([self.decode(audio, "fa", &[], "", 0)?, self.decode(audio, "en", &[], "", 0)?])
    }

    /// One decode: the text, its confidence (mean token probability, 0–1) and Whisper's
    /// probability that the clip holds no speech at all. `beam_size == 0` uses fast greedy decoding.
    fn decode(&self, audio: &[f32], language: &str, vocab: &[String], context_hint: &str, beam_size: i32) -> Result<Decoded> {
        let mut guard = self.state.lock();
        let secs = audio.len() as f32 / crate::audio::RATE as f32;
        let strategy = if beam_size > 1 {
            SamplingStrategy::BeamSearch { beam_size, patience: -1.0 }
        } else {
            // Greedy decoding: ~2x faster than beam search with the same text on clear clips.
            SamplingStrategy::Greedy { best_of: 1 }
        };
        let mut params = FullParams::new(strategy);
        let lang = if language == "auto" { None } else { Some(language) };
        params.set_language(lang);
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8) as i32;
        params.set_n_threads(threads);
        params.set_translate(false);
        params.set_no_context(true);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_special(false);
        params.set_print_timestamps(false);
        params.set_suppress_blank(true);
        // No temperature fallback: on unclear audio (noise, accents) whisper.cpp otherwise re-decodes
        // up to 5 more times at higher temperatures. That was most of the multi-second waits.
        params.set_temperature_inc(0.0);
        // Hard cap on output length: fast speech makes ~9 tokens a second. A decode stuck in a loop
        // ("... ... ...") would otherwise run to 224 tokens, seconds of GPU time on noise.
        params.set_max_tokens((secs * 12.0) as i32 + 32);
        if let Some(ctx_frames) = audio_ctx_for(secs, lang.is_none()) {
            params.set_audio_ctx(ctx_frames);
        }
        let prompt = build_initial_prompt(language, vocab, context_hint).replace('\0', "");
        if !prompt.is_empty() {
            params.set_initial_prompt(&prompt);
        }

        // Pad very short clips (< 1 s) so the encoder has something to work with; avoid copying longer clips.
        let padded;
        let input: &[f32] = if audio.len() < crate::audio::RATE as usize {
            let mut v = Vec::with_capacity(crate::audio::RATE as usize);
            v.extend_from_slice(audio);
            v.resize(crate::audio::RATE as usize, 0.0);
            padded = v;
            &padded
        } else {
            audio
        };
        // Beam-search rescue uses a temporary state so its larger beam KV buffers are freed right
        // away instead of permanently inflating the reusable greedy state.
        let mut temp_beam_state;
        let state: &mut WhisperState = if beam_size > 1 {
            temp_beam_state = self.ctx.create_state().map_err(|e| anyhow!("Could not initialize speech state: {e:?}"))?;
            &mut temp_beam_state
        } else {
            if guard.is_none() {
                let s = self.ctx.create_state().map_err(|e| anyhow!("Could not initialize speech state: {e:?}"))?;
                *guard = Some((s, Instant::now()));
            }
            let (s, last_used) = guard.as_mut().expect("state initialized above");
            *last_used = Instant::now();
            s
        };
        state.full(params, input).map_err(|e| anyhow!("Transcription failed: {e:?}"))?;
        let (mut sum, mut n) = (0.0f32, 0u32);
        let mut parts = Vec::new();
        // Track the lowest no_speech across segments that produced text: checking only segment 0
        // dropped real speech whenever a clip started with a brief breath, click, or noise burst.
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
        let text = clean_transcript_text(&collapse_repeats(&text));
        if text.is_empty() || is_hallucination(&text, conf, no_speech) || is_prompt_echo(&text, &prompt, conf, no_speech) {
            return Ok(Decoded { text: String::new(), conf: 0.0, no_speech: 1.0 });
        }
        Ok(Decoded { text, conf, no_speech })
    }
}

/// Compute Whisper's encoder context window (`audio_ctx` frames, 50 frames/s) for a clip of `secs`.
/// Bounded windows avoid O(n^2) 30-second attention on short dictations in BOTH fixed and `auto`
/// language modes (`min_ctx = 448` gives auto-detect ~9 s of encoder context + 4 s padding while
/// still running ~3× faster than the full 1500-frame window).
pub(crate) fn audio_ctx_for(secs: f32, auto_lang: bool) -> Option<i32> {
    if secs >= 25.0 {
        return None;
    }
    let min_ctx = if auto_lang { 448 } else { 256 };
    Some(((secs * 50.0) as i32 + 200).clamp(min_ctx, 1500))
}

/// Strip Whisper ellipsis artifacts (`...`, `..`, `…`) and drop punctuation-only segments so a
/// single `...` never pollutes the transcript or conditions Whisper into ellipsis-spam loops.
pub(crate) fn clean_transcript_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut dots = 0usize;
    for ch in text.chars() {
        if ch == '…' {
            if dots > 0 {
                dots = 0;
            }
            out.push(' ');
            continue;
        }
        if ch == '.' {
            dots += 1;
            continue;
        }
        if dots == 1 {
            out.push('.');
        } else if dots >= 2 {
            out.push(' ');
        }
        dots = 0;
        out.push(ch);
    }
    if dots == 1 {
        out.push('.');
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed
        .trim_start_matches(|c: char| matches!(c, '.' | ',' | '،' | ';' | ':' | '-' | '–' | '—') || c.is_whitespace())
        .trim();
    if trimmed.chars().any(char::is_alphanumeric) {
        trimmed.to_string()
    } else {
        String::new()
    }
}

/// Build a bounded `initial_prompt` combining personal vocabulary/attendee names with a short tail
/// of recent conversation or meeting topic so Whisper resolves accents, names, and domain terms
/// without overflowing its 224-token prompt window.
pub(crate) fn build_initial_prompt(language: &str, vocab: &[String], context_hint: &str) -> String {
    let sep = if language == "fa" || language == "ar" || language == "ur" { "، " } else { ", " };
    let mut vocab_part = String::new();
    for term in vocab.iter().take(32) {
        let cleaned_term = term.replace('\0', "");
        let t = cleaned_term.trim();
        if t.is_empty() {
            continue;
        }
        if !vocab_part.is_empty() && vocab_part.chars().count() + sep.len() + t.chars().count() > 240 {
            break;
        }
        if !vocab_part.is_empty() {
            vocab_part.push_str(sep);
        }
        vocab_part.push_str(t);
    }

    let hint_clean = clean_transcript_text(&context_hint.replace('\0', ""));
    let hint_tail = if hint_clean.chars().count() > 160 {
        // Keep complete words at the tail of the recent context.
        let skipped: String = hint_clean.chars().skip(hint_clean.chars().count() - 160).collect();
        skipped.split_once(' ').map(|(_, rest)| rest.to_string()).unwrap_or(skipped)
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

/// Guard against Whisper parroting `initial_prompt` verbatim on faint clicks/noise.
fn is_prompt_echo(text: &str, prompt: &str, conf: f32, no_speech: f32) -> bool {
    if prompt.is_empty() || text.trim().is_empty() {
        return false;
    }
    let norm = |s: &str| {
        s.split(|c: char| !c.is_alphanumeric() && c != '\u{200c}')
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
    };
    let t_words = norm(text);
    if t_words.len() < 3 {
        return false;
    }
    let p_words = norm(prompt);
    if p_words.len() < t_words.len() {
        return false;
    }
    // Check if the decoded text is a contiguous slice of the prompt (most common prompt-bleed mode).
    let contiguous = p_words.windows(t_words.len()).any(|w| w == t_words.as_slice());
    contiguous && (no_speech > 0.25 || conf < 0.85 || t_words.len() >= 5)
}

fn is_noise(d: &Decoded) -> bool {
    d.text.trim().is_empty()
        || d.no_speech > NO_SPEECH_HARD
        || d.conf < CONF_HARD
        || (d.no_speech > NO_SPEECH_SOFT && d.conf < CONF_SOFT)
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

/// Real Persian, as opposed to English words spelled with Persian letters.
/// A single short word is not enough: "آن" is both "that" and the English word "and".
fn looks_like_persian(text: &str) -> bool {
    const MARKERS: &[&str] = &[
        "سلام", "ممنون", "متشکرم", "باشه", "باشد", "بله", "آره", "اره", "خوب", "ببخشید",
        "هست", "هستم", "هستند", "است", "این", "برای", "ولی", "اگر", "باید", "همه",
        "داریم", "داره", "دارد", "جلسه", "فردا", "دیروز", "الان", "حالا", "کار", "توضیح",
        "چون", "چرا", "چطور", "کجا", "همین", "همان", "شما", "من", "ما", "کردم", "شد",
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

/// For Persian mode: keep the English decode when it came out in English letters and is about as sure.
fn prefer_english_fa(primary: Decoded, en: Decoded) -> (Decoded, bool) {
    if en.text.trim().is_empty() || looping(&en.text) || en.conf < KEEP_ABOVE || is_noise(&en) {
        return (primary, false);
    }
    if primary.text.trim().is_empty() || looping(&primary.text) {
        return (en, true);
    }
    if latin_fraction(&en.text) >= 0.5 && en.conf + 0.12 >= primary.conf {
        return (en, true);
    }
    if en.conf > primary.conf { (en, true) } else { (primary, false) }
}

/// Fraction of letters in `text` that belong to `language`'s native non-Latin script.
fn target_script_fraction(language: &str, text: &str) -> f32 {
    let (mut matched, mut letters) = (0.0f32, 0.0f32);
    for c in text.chars() {
        if !c.is_alphabetic() {
            continue;
        }
        letters += 1.0;
        let ok = match language {
            "el" => matches!(c, '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}'),
            "zh" | "ja" => is_cjk(c),
            "ko" => matches!(c, '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}'),
            "fa" | "ar" | "ur" => matches!(c, '\u{0600}'..='\u{06FF}'),
            "ru" | "uk" => matches!(c, '\u{0400}'..='\u{04FF}'),
            "hi" | "bn" => matches!(c, '\u{0900}'..='\u{09FF}'),
            "he" => matches!(c, '\u{0590}'..='\u{05FF}'),
            "th" => matches!(c, '\u{0E00}'..='\u{0E7F}'),
            _ => false,
        };
        if ok {
            matched += 1.0;
        }
    }
    if letters == 0.0 { 0.0 } else { matched / letters }
}

/// For any other explicit language (Greek, Chinese, Spanish, French, German, Arabic, Japanese, etc.):
/// never overwrite valid speech in the user's chosen language with an English hallucination; switch
/// to English only when primary failed/noise, or when English wins decisively over weak/Latin output.
fn prefer_english_other(language: &str, primary: Decoded, en: Decoded) -> (Decoded, bool) {
    if en.text.trim().is_empty() || looping(&en.text) || en.conf < KEEP_ABOVE || is_noise(&en) {
        return (primary, false);
    }
    if primary.text.trim().is_empty() || looping(&primary.text) || is_noise(&primary) {
        return (en, true);
    }
    let non_latin = matches!(
        language,
        "ar" | "zh" | "ja" | "hi" | "ru" | "ko" | "uk" | "ur" | "he" | "el" | "th" | "bn"
    );
    if non_latin {
        // When the primary decode genuinely produced the user's native script (Greek, Chinese, etc.)
        // with reasonable confidence, require a decisive English win before switching so accented
        // Greek/Chinese is never overwritten by Whisper's English bias.
        let native_frac = target_script_fraction(language, &primary.text);
        let margin = if native_frac >= 0.5 && primary.conf >= 0.58 { 0.14 } else { 0.05 };
        if latin_fraction(&en.text) >= 0.5 && en.conf >= 0.76 && en.conf > primary.conf + margin {
            return (en, true);
        }
    } else if en.conf >= 0.78 && en.conf > primary.conf + 0.12 {
        return (en, true);
    }
    (primary, false)
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}')
}

/// A decode stuck repeating itself ("... ... ...", the same word over and over): noise, not speech.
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
    // Repeats inside one "word" ("هایتهایتهایت…"): few distinct 3-letter pieces in a long text.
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

/// Whisper sometimes gets stuck repeating either short character chunks ("هایتهایتهایت…") or whole
/// clauses/sentences 2–3+ times in a row on trailing silence. Collapse both cleanly to one copy.
pub(crate) fn collapse_repeats(text: &str) -> String {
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
    w.ends_with(['.', '!', '?', '؟'])
}

/// Collapse consecutive repeated word sequences produced by Whisper greedy decoding loops:
/// - 3+ word phrases repeated 2+ times back-to-back (case/punctuation-insensitive), plus any
///   truncated trailing echo of the same phrase (3+ matching words hitting the end of the text).
/// - 1–2 word stutters repeated 3+ times back-to-back (preserving natural "very very" / "no, no").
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
                    // Keep the first copy; if the final copy carried terminal punctuation ('.', '?', '!')
                    // that the first lacked, preserve it on the last kept word.
                    let last_idx = i + reps * len - 1;
                    for k in 0..len {
                        if k + 1 == len && !has_terminal_punct(&words[i + k]) && has_terminal_punct(&words[last_idx]) {
                            out.push(words[last_idx].clone());
                        } else {
                            out.push(words[i + k].clone());
                        }
                    }
                    let mut next_i = i + reps * len;
                    // Also drop a truncated trailing echo of a 4+ word looped phrase (e.g. hit max_tokens).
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

pub struct Transcript {
    pub text: String,
    pub conf: f32,
}

pub struct Decoded {
    pub text: String,
    pub conf: f32,
    pub no_speech: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(text: &str, conf: f32) -> Decoded {
        Decoded { text: text.into(), conf, no_speech: 0.1 }
    }

    #[test]
    fn english_spelled_in_persian_letters_is_not_persian() {
        assert!(!looks_like_persian("یس یو کن آن"));
        assert!(!looks_like_persian("فرسی"));
    }

    #[test]
    fn real_persian_is_recognized() {
        assert!(looks_like_persian("سلام فردا جلسه داریم"));
        assert!(looks_like_persian("می‌رم خونه"));
    }

    #[test]
    fn english_letters_win_when_the_scores_are_close() {
        let (picked, switched) = prefer_english_fa(heard("یس یو کن", 0.93), heard("Yes, you can", 0.84));
        assert!(switched);
        assert_eq!(picked.text, "Yes, you can");
    }

    #[test]
    fn a_sure_persian_sentence_stays_persian() {
        let (picked, switched) = prefer_english_fa(heard("سلام جلسه داریم", 0.98), heard("hello", 0.70));
        assert!(!switched);
        assert_eq!(picked.text, "سلام جلسه داریم");
    }

    #[test]
    fn non_persian_languages_are_not_overwritten_by_english_bias() {
        let (picked, switched) = prefer_english_other("es", heard("Vamos a revisar el presupuesto mañana", 0.71), heard("Vamos a revise the budget", 0.75));
        assert!(!switched);
        assert_eq!(picked.text, "Vamos a revisar el presupuesto mañana");
        let (picked_en, switched_en) = prefer_english_other("es", heard("hola", 0.55), heard("Let's check the server", 0.86));
        assert!(switched_en);
        assert_eq!(picked_en.text, "Let's check the server");
        let (picked_ar, switched_ar) = prefer_english_other("ar", heard("مرحبا كيف حالك", 0.72), heard("hello how are you", 0.73));
        assert!(!switched_ar);
        assert_eq!(picked_ar.text, "مرحبا كيف حالك");
        // Greek & Chinese must stay in their native script even when English guesses with slightly higher conf.
        let (picked_el, switched_el) = prefer_english_other("el", heard("Καλημέρα, αύριο έχουμε συνάντηση με τον πελάτη", 0.68), heard("Good morning we have a meeting", 0.77));
        assert!(!switched_el);
        assert_eq!(picked_el.text, "Καλημέρα, αύριο έχουμε συνάντηση με τον πελάτη");
        let (picked_el_en, switched_el_en) = prefer_english_other("el", heard("οκ σεντ ιτ", 0.52), heard("OK send it to the client", 0.89));
        assert!(switched_el_en);
        assert_eq!(picked_el_en.text, "OK send it to the client");
        let (picked_zh, switched_zh) = prefer_english_other("zh", heard("我们明天上午十点开会讨论预算", 0.69), heard("We will meet tomorrow", 0.79));
        assert!(!switched_zh);
        assert_eq!(picked_zh.text, "我们明天上午十点开会讨论预算");
    }

    #[test]
    fn accented_speech_passes_noise_filter_while_room_noise_drops() {
        assert!(!is_noise(&Decoded { text: "Kubernetes cluster".into(), conf: 0.42, no_speech: 0.05 }));
        assert!(is_noise(&Decoded { text: "thank you".into(), conf: 0.45, no_speech: 0.60 }));
        assert!(is_noise(&Decoded { text: "uh".into(), conf: 0.25, no_speech: 0.10 }));
        // Ambiguous phrases are dropped only when noisy/unsure, kept when clearly spoken.
        assert!(!is_hallucination("خداحافظ", 0.94, 0.05));
        assert!(is_hallucination("خداحافظ", 0.60, 0.50));
        assert!(is_hallucination("Thanks for watching!", 0.95, 0.02));
    }

    #[test]
    fn cjk_spaceless_repeats_collapse() {
        assert_eq!(collapse_repeats("明日の会議を確認します明日の会議を確認します"), "明日の会議を確認します");
    }

    #[test]
    fn phrase_repeat_loops_collapse_cleanly() {
        assert_eq!(
            collapse_repeats("Let me know if I can help with anything though Let me know if I can help with anything though Let me know if I can help with anything though."),
            "Let me know if I can help with anything though."
        );
        assert_eq!(
            collapse_repeats("We can check that tomorrow morning. We can check that tomorrow morning."),
            "We can check that tomorrow morning."
        );
        assert_eq!(
            collapse_repeats("Check the backup job first. Check the backup job first. Check the backup"),
            "Check the backup job first."
        );
        assert_eq!(
            collapse_repeats("سلام خوبید ممنون از تماستون سلام خوبید ممنون از تماستون"),
            "سلام خوبید ممنون از تماستون"
        );
        // Natural 2x short words stay untouched; 3x stutters collapse.
        assert_eq!(collapse_repeats("that is very very good"), "that is very very good");
        assert_eq!(collapse_repeats("no, no, that is fine"), "no, no, that is fine");
        assert_eq!(collapse_repeats("I know, I know"), "I know, I know");
        assert_eq!(collapse_repeats("we should we should we should go"), "we should go");
    }

    #[test]
    fn initial_prompt_combines_vocab_and_recent_context_within_budget() {
        let vocab = vec!["Kubernetes".into(), "Alex\0Evil".into(), "PostgreSQL".into()];
        let p = build_initial_prompt("en", &vocab, "We are migrating\0 the staging database before Thursday.");
        assert!(!p.contains('\0'), "NUL byte must be stripped before Whisper FFI CString");
        assert_eq!(p, "Kubernetes, AlexEvil, PostgreSQL. We are migrating the staging database before Thursday.");
        let long_ctx = "word ".repeat(80);
        let bounded = build_initial_prompt("en", &vocab, &long_ctx);
        assert!(bounded.chars().count() <= 420, "prompt too long: {}", bounded.chars().count());
    }

    #[test]
    fn prompt_echo_guard_rejects_parroted_vocab_without_blocking_real_speech() {
        let prompt = "Kubernetes, Alex, PostgreSQL, Jira, Node.js. Let's review the release plan.";
        assert!(is_prompt_echo("Kubernetes, Alex, PostgreSQL, Jira", prompt, 0.72, 0.35));
        assert!(is_prompt_echo("Kubernetes Alex PostgreSQL Jira Node js", prompt, 0.92, 0.05));
        assert!(!is_prompt_echo("Alex is deploying Kubernetes today", prompt, 0.80, 0.05));
    }

    #[test]
    fn audio_ctx_bounds_both_auto_and_fixed_languages() {
        assert_eq!(audio_ctx_for(2.0, true), Some(448));
        assert_eq!(audio_ctx_for(2.0, false), Some(300));
        assert_eq!(audio_ctx_for(8.0, true), Some(600));
        assert_eq!(audio_ctx_for(26.0, true), None);
    }

    #[test]
    fn ellipsis_contamination_and_punctuation_only_segments_are_stripped() {
        assert_eq!(clean_transcript_text("... ..."), "");
        assert_eq!(clean_transcript_text("… . ..."), "");
        assert_eq!(clean_transcript_text("... و برای سانی میدیکا ... ..."), "و برای سانی میدیکا");
        assert_eq!(clean_transcript_text("... Square charges $2.65 + $0.15."), "Square charges $2.65 + $0.15.");
        let p = build_initial_prompt("fa", &["Moe".into()], "... ... سلام ... فردا ...");
        assert!(!p.contains("..."), "ellipsis must never enter initial_prompt: {p}");
    }
}
