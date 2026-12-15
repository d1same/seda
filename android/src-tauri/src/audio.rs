//! WAV loading and speech DSP helpers (16 kHz mono f32 for Whisper).
use anyhow::Result;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use parking_lot::Mutex;

pub const RATE: u32 = 16_000;
/// Maximum supported audio duration (3 hours) so crafted WAVs cannot exhaust mobile RAM.
pub const MAX_WAV_SECS: f64 = 3.0 * 3600.0;
const MAX_WAV_SAMPLES: usize = (RATE as usize) * 3 * 3600;

/// Read a WAV file as 16 kHz mono f32.
pub fn load_wav(path: &str) -> Result<Vec<f32>> {
    let mut r = hound::WavReader::open(path)?;
    let spec = r.spec();
    if spec.sample_rate < 4_000 || spec.sample_rate > 192_000 {
        anyhow::bail!("Unsupported WAV sample rate: {}", spec.sample_rate);
    }
    if spec.channels == 0 || spec.channels > 8 {
        anyhow::bail!("Unsupported WAV channel count: {}", spec.channels);
    }
    let ch = spec.channels as usize;
    let frames = (r.len() as usize) / ch;
    let secs = (frames as f64) / (spec.sample_rate as f64);
    if !secs.is_finite() || secs > MAX_WAV_SECS {
        anyhow::bail!("Audio recording exceeds maximum supported length (3 hours).");
    }
    let max_raw_samples = ((spec.sample_rate as u64)
        .saturating_mul(3 * 3600)
        .saturating_mul(ch as u64))
        .min(usize::MAX as u64) as usize;
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r
            .samples::<f32>()
            .take(max_raw_samples)
            .filter_map(Result::ok)
            .map(|s| if s.is_finite() { s } else { 0.0 })
            .collect(),
        hound::SampleFormat::Int => {
            if spec.bits_per_sample == 0 || spec.bits_per_sample > 32 {
                anyhow::bail!("Unsupported WAV bit depth: {}", spec.bits_per_sample);
            }
            let scale = (1u64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>()
                .take(max_raw_samples)
                .filter_map(Result::ok)
                .map(|s| s as f32 / scale)
                .collect()
        }
    };
    let mono: Vec<f32> = if ch == 1 {
        raw
    } else {
        raw.chunks(ch).map(|c| c.iter().sum::<f32>() / ch as f32).collect()
    };
    let out = if spec.sample_rate == RATE { mono } else { resample(&mono, spec.sample_rate, RATE) };
    if out.len() > MAX_WAV_SAMPLES {
        anyhow::bail!("Audio recording exceeds maximum supported length (3 hours).");
    }
    Ok(out)
}

struct PolyphaseTable {
    taps: usize,
    half: isize,
    weights: Vec<f32>,
}

const POLYPHASE_PHASES: usize = 64;

fn polyphase_table(from: u32, to: u32) -> Arc<PolyphaseTable> {
    static CACHE: OnceLock<Mutex<HashMap<(u32, u32), Arc<PolyphaseTable>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(t) = cache.lock().get(&(from, to)) {
        return t.clone();
    }
    let ratio = from as f64 / to as f64;
    // Normalized cutoff in cycles/input-sample (Nyquist = 0.5, target Nyquist = 0.5 / ratio).
    let cutoff = if ratio > 1.0 { 0.45 / ratio } else { 0.48 };
    let half = (8.0 * ratio.max(1.0)).ceil().clamp(8.0, 32.0) as isize;
    let taps = (2 * half + 1) as usize;
    let pi = std::f64::consts::PI;
    let mut weights = vec![0.0f32; POLYPHASE_PHASES * taps];
    for p in 0..POLYPHASE_PHASES {
        let frac = p as f64 / POLYPHASE_PHASES as f64;
        let row = &mut weights[p * taps..(p + 1) * taps];
        let mut wsum = 0.0f64;
        for (idx, k) in (-half..=half).enumerate() {
            let x = k as f64 - frac;
            let u = x / (half as f64 + 1.0);
            if u.abs() >= 1.0 {
                row[idx] = 0.0;
                continue;
            }
            let a = 2.0 * pi * cutoff * x;
            let sinc = if a.abs() < 1e-12 { 1.0 } else { a.sin() / a };
            let win = 0.42 + 0.50 * (pi * u).cos() + 0.08 * (2.0 * pi * u).cos();
            let w = sinc * win;
            row[idx] = w as f32;
            wsum += w;
        }
        if wsum.abs() > 1e-12 {
            let inv = (1.0 / wsum) as f32;
            for w in row.iter_mut() {
                *w *= inv;
            }
        }
    }
    let table = Arc::new(PolyphaseTable { taps, half, weights });
    cache.lock().insert((from, to), table.clone());
    table
}

/// Band-limited polyphase windowed-sinc resampler (64 precomputed phases): eliminates aliasing on
/// 44.1/48 kHz call recordings while running ~25x faster than runtime trig evaluation.
pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == 0 || to == 0 || input.is_empty() {
        return Vec::new();
    }
    if from == to {
        return input.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let out_len = ((input.len() as f64) / ratio).floor() as usize;
    if out_len == 0 {
        return Vec::new();
    }
    let table = polyphase_table(from, to);
    let taps = table.taps;
    let half = table.half;
    let weights = &table.weights;
    let in_len = input.len() as isize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let center = (i as f64 + 0.5) * ratio - 0.5;
        let base = center.floor() as isize;
        let frac = center - base as f64;
        let phase = ((frac * POLYPHASE_PHASES as f64) as usize).min(POLYPHASE_PHASES - 1);
        let row = &weights[phase * taps..(phase + 1) * taps];
        let start = base - half;
        let end = base + half;
        let mut acc = 0.0f32;
        if start >= 0 && end < in_len {
            let slice = &input[start as usize..=end as usize];
            for (s, w) in slice.iter().zip(row.iter()) {
                acc += s * w;
            }
        } else {
            for (idx, w) in row.iter().enumerate() {
                let pos = (start + idx as isize).clamp(0, in_len - 1) as usize;
                acc += input[pos] * w;
            }
        }
        out.push(acc);
    }
    out
}

pub fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
}

pub fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0f32, |m, &s| m.max(s.abs()))
}

/// Peak 50 ms window RMS across `samples` so a quiet remark inside a mostly silent chunk isn't missed.
pub fn peak_window_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let win = (RATE as usize / 20).max(1);
    samples.chunks(win).map(rms).fold(0.0f32, f32::max)
}

/// 2nd-order Butterworth high-pass filter at 80 Hz (16 kHz sample rate): strips DC offset,
/// phone handling thumps, car rumble, and AC hum while preserving all human voice fundamentals.
pub fn highpass_80hz(samples: &mut [f32]) {
    if samples.len() < 4 {
        return;
    }
    let b0: f32 = 0.9780305;
    let b1: f32 = -1.956061;
    let b2: f32 = 0.9780305;
    let a1: f32 = -1.9555782;
    let a2: f32 = 0.9565437;
    let (mut x1, mut x2, mut y1, mut y2) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for s in samples.iter_mut() {
        let x0 = *s;
        let y0 = b0 * x0 + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
        x2 = x1;
        x1 = x0;
        y2 = y1;
        y1 = y0;
        *s = y0;
    }
}

/// Per-window dynamic speech leveling: lifts quiet remote callers (earpiece/speakerphone) up to
/// clear Whisper level even when your own voice near the mic is much louder, without boosting pure
/// silence or clipping loud peaks. Returns the peak gain applied.
pub fn level_speech(samples: &mut [f32]) -> f32 {
    if samples.is_empty() {
        return 1.0;
    }
    let win = (RATE as usize / 2).max(1); // 0.5 s windows
    let target_rms = 0.085f32;
    let noise_floor = 0.0020f32;
    let max_gain = 20.0f32; // up to +26 dB for quiet phone callers

    let gains: Vec<f32> = samples
        .chunks(win)
        .map(|chunk| {
            let r = rms(chunk);
            let p = peak(chunk);
            if r < noise_floor || p < 0.004 {
                1.0
            } else {
                let by_rms = (target_rms / r).clamp(1.0, max_gain);
                let by_peak = (0.88 / p).max(1.0);
                by_rms.min(by_peak)
            }
        })
        .collect();

    let mut max_applied = 1.0f32;
    let mut cur_gain = gains.first().copied().unwrap_or(1.0);
    for (idx, chunk) in samples.chunks_mut(win).enumerate() {
        let next_gain = gains[idx];
        let n = chunk.len().max(1) as f32;
        for (i, s) in chunk.iter_mut().enumerate() {
            let t = i as f32 / n;
            let g = cur_gain + (next_gain - cur_gain) * t;
            if g > max_applied {
                max_applied = g;
            }
            let v = *s * g;
            // Smooth soft limiter above 0.90 so sudden peaks never hard-clip.
            *s = if v.abs() > 0.90 {
                v.signum() * (0.90 + 0.09 * ((v.abs() - 0.90) / 0.10).tanh())
            } else {
                v
            };
        }
        cur_gain = next_gain;
    }
    max_applied
}

/// Full mobile speech pre-conditioning: 80 Hz high-pass followed by dynamic speech leveling.
pub fn condition_speech(samples: &mut [f32]) -> f32 {
    highpass_80hz(samples);
    level_speech(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highpass_removes_dc_and_rumble_while_keeping_voice() {
        let n = RATE as usize;
        let mut dc_and_voice: Vec<f32> = (0..n)
            .map(|i| 0.35 + 0.15 * (2.0 * std::f32::consts::PI * 300.0 * i as f32 / RATE as f32).sin())
            .collect();
        highpass_80hz(&mut dc_and_voice);
        let tail = &dc_and_voice[n / 4..];
        let mean = tail.iter().sum::<f32>() / tail.len() as f32;
        assert!(mean.abs() < 0.01, "DC offset should be removed, got {mean}");
        assert!(rms(tail) > 0.09, "300 Hz speech should survive high-pass");
    }

    #[test]
    fn dynamic_leveling_lifts_quiet_caller_beside_loud_mic() {
        let mut audio = Vec::with_capacity(RATE as usize * 2);
        // Second 1: loud local mic (amp 0.70)
        for i in 0..RATE as usize {
            audio.push(0.70 * (2.0 * std::f32::consts::PI * 350.0 * i as f32 / RATE as f32).sin());
        }
        // Second 2: quiet remote caller (amp 0.015)
        for i in 0..RATE as usize {
            audio.push(0.015 * (2.0 * std::f32::consts::PI * 450.0 * i as f32 / RATE as f32).sin());
        }
        let quiet_before = rms(&audio[RATE as usize..]);
        let gain = level_speech(&mut audio);
        let quiet_after = rms(&audio[RATE as usize..]);
        assert!(gain > 3.0);
        assert!(quiet_after > quiet_before * 3.0, "quiet caller should be boosted ({quiet_before} -> {quiet_after})");
        assert!(peak(&audio) <= 0.995);
    }

    #[test]
    fn polyphase_resample_48k_to_16k_preserves_speech_and_attenuates_aliasing() {
        let n = 48_000usize;
        let voice: Vec<f32> = (0..n).map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin()).collect();
        let high: Vec<f32> = (0..n).map(|i| (2.0 * std::f32::consts::PI * 12_000.0 * i as f32 / 48_000.0).sin()).collect();
        let down_voice = resample(&voice, 48_000, 16_000);
        let down_high = resample(&high, 48_000, 16_000);
        assert_eq!(down_voice.len(), 16_000);
        assert!(rms(&down_voice[200..15_800]) > 0.65);
        assert!(rms(&down_high[200..15_800]) < 0.05);
    }
}
