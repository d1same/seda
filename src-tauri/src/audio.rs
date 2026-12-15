//! Microphone and system-audio capture. The mic is opened only while recording so Windows' "mic in use"
//! indicator is not permanently on. Output is 16 kHz mono f32, the format Whisper expects.
use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, Sender, bounded};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

pub const RATE: u32 = 16_000;
/// Device name meaning "what this PC is playing" (loopback of the default speakers): the other
/// people in a call.
pub const SYSTEM: &str = "@system";

pub struct Recording {
    stop_tx: Sender<()>,
    done_rx: Receiver<Result<Vec<f32>>>,
    level: Arc<AtomicU32>,
    /// Captured audio so far at the device rate, shared so it can be transcribed while you talk.
    buf: Arc<Mutex<Buf>>,
    rate: u32,
    loopback: bool,
    /// When the stream started: sample 0 of this recording. Lines a loopback track up with the mic.
    pub started: Instant,
}

/// How far a loopback track may fall behind the clock before the gap is filled with silence. The
/// same in the audio callback and in `drain`, so audio after a pause lands where it was played.
#[allow(non_snake_case)]
fn GAP_SLACK(rate: u32) -> usize {
    rate as usize / 20
}

/// The recorder's buffer and how many device-rate samples it has produced in total.
struct Buf {
    data: Vec<f32>,
    written: usize,
}

impl Buf {
    /// Loopback only: Windows sends nothing while nothing plays. Count that time as silence (up to
    /// 50 ms ago, so audio still on its way isn't overtaken) so the track keeps time with the clock.
    /// Clamped to `max_buf_samples` so resuming from Windows sleep/hibernate never causes an OOM.
    fn fill_gap(&mut self, started: Instant, rate: u32) {
        let expected = (started.elapsed().as_secs_f64() * rate as f64) as usize;
        let gap = expected.saturating_sub(self.written);
        let slack = GAP_SLACK(rate);
        if gap > slack {
            let want = gap - slack;
            let max_buf_samples = (rate as usize).saturating_mul(120).max(48_000 * 60);
            let pad = want.min(max_buf_samples.saturating_sub(self.data.len()));
            if pad > 0 {
                let n = self.data.len();
                self.data.resize(n + pad, 0.0);
            }
            self.written += want;
        }
    }
}

impl Recording {
    /// Latest input level, roughly 0.0–1.0.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    /// Takes everything recorded since the last call, as 16 kHz mono (recording continues).
    /// For long recordings (meetings), so the buffer never grows.
    pub fn drain(&self) -> Vec<f32> {
        let raw = {
            let mut b = self.buf.lock();
            if self.loopback {
                b.fill_gap(self.started, self.rate);
            }
            // Only take whole exact resampling blocks when possible (e.g. 441 in = 160 out for 44.1 kHz,
            // 3 in = 1 out for 48 kHz) so leftover device samples stay for the next drain and mic/speaker
            // tracks never drift apart over long meetings.
            let g = gcd(self.rate, RATE);
            let block_in = (self.rate / g) as usize;
            let take = if block_in > 0 && block_in <= 2048 {
                (b.data.len() / block_in) * block_in
            } else {
                let step = self.rate as f64 / RATE as f64;
                let out = (b.data.len() as f64 / step) as usize;
                ((out as f64 * step).round() as usize).min(b.data.len())
            };
            let taken = b.data.drain(..take).collect::<Vec<f32>>();
            // Release excess capacity after a temporary stall/spike so multi-hour meetings stay lean.
            let max_idle_cap = (self.rate as usize) * 4;
            if b.data.len() <= max_idle_cap / 2 && b.data.capacity() > max_idle_cap * 2 {
                b.data.shrink_to(max_idle_cap);
            }
            taken
        };
        resample(&raw, self.rate, RATE)
    }

    pub fn stop(self) -> Result<Vec<f32>> {
        let _ = self.stop_tx.send(());
        self.done_rx.recv().map_err(|_| anyhow!("recorder thread died"))?
    }
}

/// Names of the microphones Windows offers (for the picker in Settings / setup).
pub fn input_devices() -> Vec<String> {
    cpal::default_host()
        .input_devices()
        .map(|ds| ds.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

/// The speakers Windows plays to by default (what a call usually comes out of).
pub fn default_output_name() -> Option<String> {
    cpal::default_host().default_output_device().and_then(|d| d.name().ok())
}

/// Names of the speakers/headsets Windows offers (all of them are recorded in a meeting).
/// Each name once: several monitors can report the same name, and opening by name would just
/// record that first device again.
pub fn output_devices() -> Vec<String> {
    let mut names: Vec<String> = cpal::default_host()
        .output_devices()
        .map(|ds| ds.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    names.retain(|n| seen.insert(n.clone()));
    names
}

/// The microphone to use: the one named in settings if it's still connected, else Windows' default.
fn pick_device(name: &str) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if !name.is_empty() {
        if let Ok(mut ds) = host.input_devices() {
            if let Some(d) = ds.find(|d| d.name().map(|n| n == name).unwrap_or(false)) {
                return Ok(d);
            }
        }
        crate::log::log(format!("microphone '{name}' not found, using the Windows default"));
    }
    host.default_input_device().context("No microphone found")
}

/// Why a recording came out silent, in words the user can act on. None = it's fine.
pub fn silence_reason(samples: &[f32]) -> Option<&'static str> {
    let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    if peak == 0.0 {
        // Exactly zero: Windows hands apps silence when "Let desktop apps access your microphone" is off.
        Some("Windows is blocking the mic: Settings → Privacy → Microphone → allow desktop apps")
    } else if peak < 0.004 && rms(samples) < 0.0015 {
        Some("Mic is almost silent — pick another microphone in Seda's Settings")
    } else {
        None
    }
}

/// Peak 50 ms window RMS across `samples`. Unlike whole-chunk RMS, this stays sensitive to a
/// quiet 1-second remark sitting inside a mostly silent 20-second meeting chunk.
pub fn peak_window_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let win = (RATE as usize / 20).max(1);
    samples.chunks(win).map(rms).fold(0.0f32, f32::max)
}

/// 2nd-order Butterworth high-pass filter at 80 Hz (16 kHz sample rate), applied in place.
/// Removes DC offset, HVAC/fan rumble, and desk thumps without touching vocal fundamentals (>85 Hz).
pub fn highpass_speech_in_place(samples: &mut [f32]) {
    if samples.len() < 4 {
        return;
    }
    // Pre-computed bilinear-transform biquad coefficients for fc = 80 Hz, fs = 16000 Hz, Q = 1/sqrt(2).
    let w0 = std::f64::consts::TAU * 80.0 / RATE as f64;
    let cos_w0 = w0.cos();
    let alpha = w0.sin() / std::f64::consts::SQRT_2;
    let a0 = 1.0 + alpha;
    let b0 = ((1.0 + cos_w0) * 0.5) / a0;
    let b1 = -(1.0 + cos_w0) / a0;
    let b2 = b0;
    let a1 = (-2.0 * cos_w0) / a0;
    let a2 = (1.0 - alpha) / a0;

    let (mut x1, mut x2, mut y1, mut y2) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for s in samples.iter_mut() {
        let x0 = *s as f64;
        let y0 = b0 * x0 + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
        x2 = x1;
        x1 = x0;
        y2 = y1;
        y1 = y0;
        *s = y0 as f32;
    }
}

/// 2nd-order Butterworth high-pass filter at 80 Hz (16 kHz sample rate).
#[cfg(test)]
pub fn highpass_speech(samples: &[f32]) -> Vec<f32> {
    let mut out = samples.to_vec();
    highpass_speech_in_place(&mut out);
    out
}

/// Prepare microphone or meeting speaker audio for VAD and Whisper in a single heap allocation:
/// 1. 80 Hz high-pass filter removes DC offset and low-frequency room rumble.
/// 2. Smooth windowed dynamic leveling gently lifts quiet/distant speakers (even in the same
///    meeting chunk as a loud speaker) toward Whisper's ~0.13 RMS sweet spot while leaving
///    room-noise silence untouched and soft-limiting peaks cleanly.
pub fn normalize_for_asr(samples: &[f32]) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    let mut out = samples.to_vec();
    highpass_speech_in_place(&mut out);
    let frame = (RATE as usize / 10).max(1); // 100 ms analysis frames
    let n_frames = out.len().div_ceil(frame);
    let mut gains = Vec::with_capacity(n_frames);
    let mut any_speech = false;
    for chunk in out.chunks(frame) {
        let r = rms(chunk);
        if r < 0.0022 {
            // Pure silence / noise floor: never amplify hiss.
            gains.push(1.0f32);
        } else {
            any_speech = true;
            // Bring quiet voices up cleanly (up to +20 dB) and gently tame overly hot tracks.
            let g = if r < 0.10 {
                (0.13 / r).min(10.0)
            } else if r > 0.28 {
                (0.22 / r).max(0.55)
            } else {
                1.0
            };
            gains.push(g);
        }
    }
    if !any_speech {
        return out;
    }

    // Bidirectional in-place smoothing so gain rises slightly ahead of a quiet word and decays
    // smoothly without pumping or clipping sudden loud syllables.
    for i in (0..gains.len().saturating_sub(1)).rev() {
        if gains[i] > gains[i + 1] {
            gains[i] = gains[i].min(gains[i + 1] * 1.4 + 0.25);
        }
    }
    for i in 1..gains.len() {
        let prev = gains[i - 1];
        let cur = gains[i];
        gains[i] = if cur < prev {
            // Fast gain reduction (attack) when a loud speaker jumps in.
            prev * 0.25 + cur * 0.75
        } else {
            // Gentle gain recovery (release) so background noise doesn't breathe between words.
            prev * 0.55 + cur * 0.45
        };
    }

    for (fi, chunk) in out.chunks_mut(frame).enumerate() {
        let g0 = if fi == 0 { gains[0] } else { gains[fi - 1] };
        let g1 = gains[fi];
        let len = chunk.len().max(1) as f32;
        for (j, s) in chunk.iter_mut().enumerate() {
            let t = j as f32 / len;
            let gain = g0 + (g1 - g0) * t;
            let y = *s * gain;
            *s = if y.abs() > 0.95 {
                y.signum() * (0.95 + 0.04 * ((y.abs() - 0.95) / 0.04).tanh())
            } else {
                y
            };
        }
    }
    out
}

pub fn start(device: &str) -> Result<Recording> {
    let device = device.to_string();
    let (stop_tx, stop_rx) = bounded::<()>(1);
    let (done_tx, done_rx) = bounded(1);
    let (ready_tx, ready_rx) = bounded::<Result<(u32, Instant)>>(1);
    let level = Arc::new(AtomicU32::new(0));
    let lvl = level.clone();
    // Start modest (~576 KB per track instead of 5.76 MB) since meeting tracks drain every second.
    let buf = Arc::new(Mutex::new(Buf { data: Vec::with_capacity(48_000 * 3), written: 0 }));
    let loopback = device.starts_with(SYSTEM);
    let shared = buf.clone();

    std::thread::spawn(move || {
        let built = build_stream(&device, buf.clone(), lvl);
        let (stream, rate, started) = match built {
            Ok(v) => v,
            Err(e) => {
                let _ = ready_tx.send(Err(e));
                return;
            }
        };
        let _ = ready_tx.send(Ok((rate, started)));
        let _ = stop_rx.recv();
        drop(stream);
        let samples = std::mem::take(&mut buf.lock().data);
        let _ = done_tx.send(Ok(resample(&samples, rate, RATE)));
    });

    let (rate, started) = ready_rx.recv().map_err(|_| anyhow!("recorder thread died"))??;
    Ok(Recording { stop_tx, done_rx, level, buf: shared, rate, loopback, started })
}

fn build_stream(name: &str, buf: Arc<Mutex<Buf>>, level: Arc<AtomicU32>) -> Result<(cpal::Stream, u32, Instant)> {
    // "@system" = the default speakers; "@system:<name>" = that output device (headset, dock, …).
    let loopback = name.starts_with(SYSTEM);
    let device = if loopback {
        let host = cpal::default_host();
        match name.strip_prefix(SYSTEM).and_then(|r| r.strip_prefix(':')) {
            Some(n) => host.output_devices()?.find(|d| d.name().map(|x| x == n).unwrap_or(false)).context("Output device not found")?,
            None => host.default_output_device().context("No speakers found")?,
        }
    } else {
        pick_device(name)?
    };
    let config = if loopback { device.default_output_config() } else { device.default_input_config() }
        .context("Audio device config unavailable")?;
    let channels = (config.channels() as usize).max(1);
    let rate = config.sample_rate().0;
    crate::log::log(format!(
        "{}: {} ({rate} Hz, {channels} ch, {:?})",
        if loopback { "system audio" } else { "mic" },
        device.name().unwrap_or_default(),
        config.sample_format()
    ));
    let err_logged = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let err_label = if loopback { "system audio" } else { "mic" };
    let err = move |e| {
        if !err_logged.swap(true, Ordering::Relaxed) {
            crate::log::log(format!("{err_label} stream error: {e}"));
        }
    };

    // Windows sends loopback audio only while something is playing. Fill the gaps with silence so
    // the track stays in step with the clock (and with the mic track).
    // Hard safety cap (~2 min of undrained audio per stream) prevents unbounded RAM growth if a
    // consumer stalls or a recording is left open unexpectedly.
    let max_buf_samples = (rate as usize).saturating_mul(120).max(48_000 * 60);
    let started = Instant::now();
    let mut scratch: Vec<f32> = Vec::with_capacity(2048);
    let mut push_frames = move |mut frame_iter: &mut dyn Iterator<Item = f32>, len: usize| {
        scratch.clear();
        let frames = len / channels;
        if scratch.capacity() < frames {
            scratch.reserve(frames);
        }
        let mut acc = 0.0f32;
        let mut sum_sq = 0.0f32;
        for (i, s) in (&mut frame_iter).enumerate() {
            acc += s;
            if (i + 1) % channels == 0 {
                let m = acc / channels as f32;
                sum_sq += m * m;
                scratch.push(m);
                acc = 0.0;
            }
        }
        let rms = (sum_sq / scratch.len().max(1) as f32).sqrt();
        level.store((rms * 6.0).min(1.0).to_bits(), Ordering::Relaxed);
        let mut b = buf.lock();
        if loopback {
            let expected = (started.elapsed().as_secs_f64() * rate as f64) as usize;
            let gap = expected.saturating_sub(b.written + scratch.len());
            if gap > GAP_SLACK(rate) {
                let pad = gap.min(max_buf_samples.saturating_sub(b.data.len()));
                let n = b.data.len();
                b.data.resize(n + pad, 0.0);
                b.written += gap;
            }
        }
        b.written += scratch.len();
        b.data.extend_from_slice(&scratch);
        if b.data.len() > max_buf_samples {
            let drop_n = b.data.len() - max_buf_samples;
            b.data.drain(..drop_n);
        }
    };

    let cfg: cpal::StreamConfig = config.clone().into();
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(
            &cfg,
            move |d: &[f32], _: &_| push_frames(&mut d.iter().map(|&s| if s.is_finite() { s } else { 0.0 }), d.len()),
            err,
            None,
        )?,
        cpal::SampleFormat::I16 => device.build_input_stream(
            &cfg,
            move |d: &[i16], _: &_| push_frames(&mut d.iter().map(|s| *s as f32 / 32768.0), d.len()),
            err,
            None,
        )?,
        cpal::SampleFormat::U16 => device.build_input_stream(
            &cfg,
            move |d: &[u16], _: &_| push_frames(&mut d.iter().map(|s| (*s as f32 - 32768.0) / 32768.0), d.len()),
            err,
            None,
        )?,
        cpal::SampleFormat::I32 => device.build_input_stream(
            &cfg,
            move |d: &[i32], _: &_| push_frames(&mut d.iter().map(|s| *s as f32 / 2_147_483_648.0), d.len()),
            err,
            None,
        )?,
        f => return Err(anyhow!("Unsupported microphone format {f:?}")),
    };
    stream.play()?;
    Ok((stream, rate, started))
}

/// Read any WAV file as 16 kHz mono f32.
pub fn load_wav(path: &str) -> Result<Vec<f32>> {
    let mut r = hound::WavReader::open(path)?;
    let spec = r.spec();
    let ch = spec.channels.max(1) as usize;
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r
            .samples::<f32>()
            .filter_map(Result::ok)
            .map(|s| if s.is_finite() { s } else { 0.0 })
            .collect(),
        hound::SampleFormat::Int => {
            if spec.bits_per_sample == 0 || spec.bits_per_sample > 32 {
                anyhow::bail!("Unsupported WAV bit depth: {}", spec.bits_per_sample);
            }
            let scale = (1u64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>().filter_map(Result::ok).map(|s| s as f32 / scale).collect()
        }
    };
    let mono: Vec<f32> = if ch == 1 {
        raw
    } else {
        raw.chunks(ch).map(|c| c.iter().sum::<f32>() / ch as f32).collect()
    };
    if spec.sample_rate == RATE {
        return Ok(mono);
    }
    Ok(resample(&mono, spec.sample_rate, RATE))
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}

pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == 0 || to == 0 || input.is_empty() {
        return Vec::new();
    }
    if from == to {
        return input.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let n = ((input.len() as u64 * to as u64) / from as u64) as usize;
    if from < to {
        // Linear interpolation when upsampling (e.g. 8 kHz Bluetooth HFP → 16 kHz) to avoid staircase noise.
        return (0..n)
            .map(|i| {
                let pos = i as f64 * ratio;
                let lo = (pos as usize).min(input.len() - 1);
                let hi = (lo + 1).min(input.len() - 1);
                let frac = (pos - lo as f64) as f32;
                input[lo] * (1.0 - frac) + input[hi] * frac
            })
            .collect();
    }
    // Fast precomputed polyphase Hann-windowed sinc FIR downsampler (e.g. 48/44.1 kHz → 16 kHz).
    // Precomputing 64 fractional phases removes all sin()/cos() calls from the audio loop (~25x faster
    // during multi-track meetings) while keeping >40 dB stopband rejection against consonant aliasing.
    const PHASES: usize = 64;
    let cutoff = 0.92 / ratio; // slightly below target Nyquist
    let half_taps = ((4.0 * ratio).ceil() as isize).clamp(6, 16);
    let taps = (half_taps * 2 + 2) as usize;
    let mut table = vec![0.0f32; PHASES * taps];
    for p in 0..PHASES {
        let frac = (p as f64 + 0.5) / PHASES as f64;
        let row = &mut table[p * taps..(p + 1) * taps];
        let mut wsum = 0.0f64;
        for (idx, slot) in row.iter_mut().enumerate() {
            let offset = idx as isize - half_taps;
            let d = offset as f64 - frac;
            let norm_d = d / (half_taps as f64 + 1.0);
            if norm_d.abs() >= 1.0 {
                *slot = 0.0;
                continue;
            }
            let x = std::f64::consts::PI * cutoff * d;
            let sinc = if x.abs() < 1e-8 { 1.0 } else { x.sin() / x };
            let hann = 0.5 * (1.0 + (std::f64::consts::PI * norm_d).cos());
            let w = sinc * hann;
            *slot = w as f32;
            wsum += w;
        }
        if wsum.abs() > 1e-9 {
            let inv = (1.0 / wsum) as f32;
            for w in row.iter_mut() {
                *w *= inv;
            }
        }
    }

    let len = input.len() as isize;
    (0..n)
        .map(|i| {
            let center = (i as f64 + 0.5) * ratio;
            let base = center.floor() as isize;
            let frac = center - base as f64;
            let phase = ((frac * PHASES as f64) as usize).min(PHASES - 1);
            let row = &table[phase * taps..(phase + 1) * taps];
            let start = base - half_taps;
            if start >= 0 && start + taps as isize <= len {
                // Fast interior slice: zero bounds checks per tap, auto-vectorizable.
                let slice = &input[start as usize..start as usize + taps];
                let mut sum = 0.0f32;
                for (s, w) in slice.iter().zip(row.iter()) {
                    sum += s * w;
                }
                sum
            } else {
                let mut sum = 0.0f32;
                let mut wsum = 0.0f32;
                for (idx, &w) in row.iter().enumerate() {
                    let k = start + idx as isize;
                    if k >= 0 && k < len {
                        sum += input[k as usize] * w;
                        wsum += w;
                    }
                }
                if wsum.abs() > 1e-6 { sum / wsum } else { 0.0 }
            }
        })
        .collect()
}

pub fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
}

pub fn save_wav(path: &std::path::Path, samples: &[f32]) -> Result<()> {
    let spec = hound::WavSpec { channels: 1, sample_rate: RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(path, spec)?;
    for s in samples {
        w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16)?;
    }
    w.finalize()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, rate: u32, secs: f32, amp: f32) -> Vec<f32> {
        let n = (rate as f32 * secs) as usize;
        (0..n).map(|i| amp * (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin()).collect()
    }

    #[test]
    fn highpass_removes_dc_and_rumble_while_keeping_voice() {
        let mut sig = sine(400.0, RATE, 0.5, 0.2);
        // Add heavy DC offset + 25 Hz rumble.
        for (i, s) in sig.iter_mut().enumerate() {
            *s += 0.35 + 0.25 * (std::f32::consts::TAU * 25.0 * i as f32 / RATE as f32).sin();
        }
        let filtered = highpass_speech(&sig);
        let tail = &filtered[RATE as usize / 8..]; // after filter settles
        let dc = tail.iter().sum::<f32>() / tail.len() as f32;
        assert!(dc.abs() < 0.01, "DC offset remained: {dc}");
        let r = rms(tail);
        // 400 Hz sine of amplitude 0.2 has RMS ~0.141.
        assert!(r > 0.12 && r < 0.18, "unexpected speech RMS after highpass: {r}");
    }

    #[test]
    fn dynamic_leveling_lifts_quiet_speaker_beside_loud_speaker() {
        let loud = sine(350.0, RATE, 1.0, 0.35);
        let quiet = sine(500.0, RATE, 1.0, 0.02);
        let silence = vec![0.0f32; RATE as usize];
        let mut combined = Vec::new();
        combined.extend_from_slice(&loud);
        combined.extend_from_slice(&quiet);
        combined.extend_from_slice(&silence);

        let out = normalize_for_asr(&combined);
        let quiet_in_rms = rms(&quiet);
        let quiet_out_rms = rms(&out[RATE as usize + 3200..RATE as usize * 2 - 1600]);
        let silence_out_rms = rms(&out[RATE as usize * 2 + 3200..]);
        assert!(quiet_out_rms > quiet_in_rms * 3.0, "quiet speaker was not lifted enough: {quiet_in_rms} -> {quiet_out_rms}");
        assert!(silence_out_rms < 0.001, "silence should remain silent: {silence_out_rms}");
    }

    #[test]
    fn windowed_sinc_resample_attenuates_high_freq_aliasing() {
        let voice = sine(1000.0, 48_000, 0.25, 0.5);
        let voice_16k = resample(&voice, 48_000, 16_000);
        let voice_rms = rms(&voice_16k[400..voice_16k.len() - 400]);
        assert!(voice_rms > 0.30, "1 kHz speech lost too much energy: {voice_rms}");

        // 14 kHz tone is above 8 kHz Nyquist for 16 kHz output; must be strongly rejected.
        let alias = sine(14_000.0, 48_000, 0.25, 0.5);
        let alias_16k = resample(&alias, 48_000, 16_000);
        let alias_rms = rms(&alias_16k[400..alias_16k.len() - 400]);
        assert!(alias_rms < 0.04, "14 kHz aliased too strongly into 16 kHz output: {alias_rms}");
    }

    #[test]
    fn peak_window_rms_detects_quiet_short_speech_in_long_silence() {
        let mut buf = vec![0.0f32; RATE as usize * 15];
        let burst = sine(440.0, RATE, 0.5, 0.01);
        buf[RATE as usize * 5..RATE as usize * 5 + burst.len()].copy_from_slice(&burst);
        assert!(rms(&buf) < 0.0015);
        assert!(peak_window_rms(&buf) > 0.005);
    }

    #[test]
    fn load_wav_rejects_zero_bit_depth() {
        let path = std::env::temp_dir().join(format!("seda-bad-wav-{}.wav", std::process::id()));
        // Minimal 44-byte PCM WAV header with bits_per_sample = 0 (must return Err, never underflow-panic).
        let mut hdr = [0u8; 44];
        hdr[0..4].copy_from_slice(b"RIFF");
        hdr[4..8].copy_from_slice(&36u32.to_le_bytes());
        hdr[8..12].copy_from_slice(b"WAVE");
        hdr[12..16].copy_from_slice(b"fmt ");
        hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
        hdr[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
        hdr[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
        hdr[24..28].copy_from_slice(&16_000u32.to_le_bytes());
        hdr[34..36].copy_from_slice(&0u16.to_le_bytes()); // bits_per_sample = 0
        hdr[36..40].copy_from_slice(b"data");
        hdr[40..44].copy_from_slice(&0u32.to_le_bytes());
        std::fs::write(&path, &hdr).unwrap();
        let res = load_wav(&path.to_string_lossy());
        let _ = std::fs::remove_file(&path);
        assert!(res.is_err(), "expected Err on 0-bit WAV");
    }
}
