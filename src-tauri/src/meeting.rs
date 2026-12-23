//! Meetings: you (the mic) and everyone else (what the PC plays) are recorded as two tracks and
//! transcribed while the meeting runs, so the transcript is ready when it ends. Then the local
//! writing AI turns it into notes. Nothing leaves the computer.
use crate::{Core, audio, log};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tauri::Emitter;

#[derive(Serialize, Deserialize, Clone)]
pub struct Segment {
    /// "You" or "Them".
    pub who: String,
    /// Seconds from the start of the meeting.
    pub start: f32,
    #[serde(default)]
    pub end: f32,
    pub text: String,
}

pub struct Meeting {
    pub started: Instant,
    pub segments: Arc<Mutex<Vec<Segment>>>,
    /// What the user types in the notepad during the meeting.
    pub my_notes: Arc<Mutex<String>>,
    running: Arc<AtomicBool>,
    worker: std::thread::JoinHandle<()>,
    /// Writes the meeting to the database every few seconds, so a crash keeps it.
    checkpoint: std::thread::JoinHandle<()>,
    live: LiveNotes,
    /// The meeting's row. It exists from the start (marked live) and is checkpointed.
    pub id: i64,
    /// True when this continues an earlier meeting (Resume).
    pub resumed: bool,
    /// Where the clock starts (a resumed meeting continues from its earlier length).
    pub offset: f32,
    /// The earlier session's transcript (a resumed meeting adds to it).
    prev: Vec<Segment>,
    /// Outlook appointment that covers this call, filled in shortly after the mics open.
    pub appointment: Arc<Mutex<crate::smart::Appointment>>,
    /// True once the user manually renamed a speaker live; prevents delayed Outlook / speech
    /// auto-discovery from overwriting their chosen name.
    manual_speaker: Arc<AtomicBool>,
}

/// What a resumed meeting continues from.
pub struct Resume {
    pub id: i64,
    pub offset: f32,
    pub segments: Vec<Segment>,
    pub my_notes: String,
    /// Part notes saved with the meeting, and the meeting time they cover.
    pub parts: Vec<String>,
    pub until: f32,
}

/// Notes for marathon 60+ minute meetings are written in ~20-minute stretches while the meeting
/// is still going, so each part keeps rich context and fewer merges are needed.
pub const WINDOW_SECS: f32 = 1200.0;
/// Up to this much transcript (~55–65 minutes of talk, after coalescing short pauses) notes are
/// written holistically in a single pass inside the 24k-token context — preventing lossy merge drops.
const SINGLE_PASS_CHARS: usize = 38_000;
/// Non-Latin scripts (Persian, Arabic, CJK, Cyrillic, Devanagari, Hebrew, etc.) use ~1.5-2x more
/// model tokens per character, so ~45–55 minutes fits cleanly in one holistic pass inside 24k context.
const SINGLE_PASS_CHARS_DENSE: usize = 26_000;
/// How often a running meeting is saved to the database.
const CHECKPOINT_EVERY: Duration = Duration::from_secs(15);

pub struct LiveNotes {
    /// `(parts, done_until_secs)` under a single mutex so checkpoints never pair new parts with an old `until`.
    state: Arc<Mutex<(Vec<String>, f32)>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// The transcript lines of one stretch of the meeting, without echoes, in time order.
fn window(segs: &[Segment], from: f32, to: f32) -> Vec<Segment> {
    let mut w: Vec<Segment> = segs.iter().filter(|s| s.start >= from && s.start < to && (s.who != "You" || !is_echo(s, segs))).cloned().collect();
    w.sort_by(|a, b| a.start.total_cmp(&b.start));
    w
}

/// Longest piece transcribed at once when nobody pauses (12 s keeps live chat streaming fast while
/// giving Whisper enough sentence context on compressed phone/VoIP audio).
const MAX_CHUNK_SECS: f32 = 12.0;

/// One audio source and the part of it that hasn't been transcribed yet.
struct Track {
    who: &'static str,
    rec: Option<audio::Recording>,
    pending: Vec<f32>,
    /// Meeting time (seconds) where `pending` starts.
    pending_start: f32,
    wav: Option<hound::WavWriter<std::io::BufWriter<std::fs::File>>>,
}

/// When someone talks continuously past MAX_CHUNK_SECS without a pause, split at the
/// quietest 100 ms valley in the last 4 seconds so we avoid slicing a word in half.
fn quietest_cut(samples: &[f32], rate: usize) -> usize {
    let win = (rate / 10).max(1); // 100 ms
    let search_from = samples.len().saturating_sub(rate * 4);
    if samples.len() <= search_from + win {
        return samples.len();
    }
    let mut best_pos = samples.len();
    let mut best_energy = f32::INFINITY;
    let mut pos = search_from;
    while pos + win <= samples.len() {
        let e: f32 = samples[pos..pos + win].iter().map(|s| s * s).sum();
        if e < best_energy {
            best_energy = e;
            best_pos = pos + win / 2;
        }
        pos += win / 2;
    }
    best_pos
}

impl Track {
    /// wav: where to save the audio, or None to keep nothing but the transcript (the default).
    fn open(who: &'static str, device: &str, wav: Option<std::path::PathBuf>, offset: f32) -> anyhow::Result<Self> {
        let rec = audio::start(device)?;
        let spec = hound::WavSpec { channels: 1, sample_rate: audio::RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let wav = wav.and_then(|p| hound::WavWriter::create(p, spec).ok());
        Ok(Self { who, rec: Some(rec), pending: Vec::new(), pending_start: offset, wav })
    }

    fn take(&mut self, new: Vec<f32>) {
        if let Some(w) = self.wav.as_mut() {
            for s in &new {
                let _ = w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16);
            }
        }
        self.pending.extend(new);
    }

    /// Transcribe finished sentences (up to the last pause), or everything when `all`.
    /// Returns `(Segment, asr_confidence)` pairs so low-confidence VoIP garbles can be excluded
    /// from Whisper's rolling `initial_prompt` (preventing hallucination cascades).
    fn transcribe(&mut self, core: &Core, language: &str, vocab: &[String], context_hint: &str, all: bool) -> Vec<(Segment, f32)> {
        let rate = audio::RATE as f32;
        let lead_in = (audio::RATE as usize * 6) / 10; // keep 0.6 s quiet lead-in if speech starts next tick
        // Fast-path for silent tracks (e.g. idle HDMI/DisplayPort monitor outputs during a call):
        // drop silence immediately without running high-pass, dynamic leveling, or Silero VAD.
        if !all && self.pending.len() > audio::RATE as usize * 2 && audio::peak_window_rms(&self.pending) <= 0.0015 {
            let drop_n = self.pending.len().saturating_sub(lead_in);
            if drop_n > 0 {
                self.pending.drain(..drop_n);
                self.pending_start += drop_n as f32 / rate;
            }
            return Vec::new();
        }
        let mut out = Vec::new();
        loop {
            let max = (MAX_CHUNK_SECS * rate) as usize;
            let cut = if all && self.pending.len() <= max {
                self.pending.len()
            } else if self.pending.len() > max {
                core.asr
                    .read()
                    .as_ref()
                    .and_then(|a| a.pause_cut_meeting(&self.pending[..max]))
                    .unwrap_or_else(|| quietest_cut(&self.pending[..max], audio::RATE as usize))
            } else {
                match core.asr.read().as_ref().and_then(|a| a.pause_cut_meeting(&self.pending)) {
                    Some(c) => c,
                    None => break,
                }
            };
            if cut == 0 {
                break;
            }
            let chunk: Vec<f32> = self.pending.drain(..cut).collect();
            let start = self.pending_start;
            self.pending_start += cut as f32 / rate;
            // Use peak 50 ms window RMS instead of whole-chunk RMS so a quiet remote speaker's
            // short remark inside a mostly silent chunk is never dropped before normalization/VAD.
            if audio::peak_window_rms(&chunk) > 0.0015 {
                let text = core.asr.read().as_ref().map(|a| a.transcribe_with_context(&chunk, language, vocab, context_hint));
                if let Some(Ok(res)) = text {
                    let trimmed = res.text.trim();
                    let word_count = trimmed.split_whitespace().count();
                    // Drop tiny 1-2 word low-confidence VoIP noise blips ("Dek.", "Ezzo.", "swap swap")
                    // while keeping real accented sentences and confident short replies ("Yes", "OK").
                    if !trimmed.is_empty() && !(word_count <= 2 && res.conf < 0.45) {
                        // Corrections you taught Seda while dictating apply here too.
                        let text = core.store.apply_fixes(trimmed);
                        out.push((Segment { who: self.who.to_string(), start, end: self.pending_start, text }, res.conf));
                    }
                }
            }
            if self.pending.is_empty() {
                let max_cap = audio::RATE as usize * 20;
                if self.pending.capacity() > max_cap {
                    self.pending.shrink_to(audio::RATE as usize * 10);
                }
                break;
            }
        }
        out
    }

    fn finish(mut self) {
        if let Some(w) = self.wav.take() {
            let _ = w.finalize();
        }
    }
}

/// Backstop for echo the canceller missed (very loud speakers, a laptop mic next to them): a "You"
/// line that repeats what "Them" said a moment earlier. Only clear repeats count, so a short "yes,
/// exactly" said while they talk is kept (the old time-overlap rule dropped those).
fn is_echo(seg: &Segment, others: &[Segment]) -> bool {
    let nearby = others.iter().any(|o| o.who != seg.who && (o.start - seg.start).abs() < 8.0);
    if !nearby {
        return false;
    }
    let words = |t: &str| t.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()).filter(|w| !w.is_empty()).collect::<std::collections::HashSet<_>>();
    let mine = words(&seg.text);
    mine.len() >= 4
        && others.iter().filter(|o| o.who != seg.who && (o.start - seg.start).abs() < 8.0).any(|o| {
            let shared = mine.intersection(&words(&o.text)).count();
            shared >= 4 && shared * 10 >= mine.len() * 6
        })
}

/// The transcript as it is saved: echoes removed, in time order.
pub fn clean_transcript(segs: &[Segment]) -> Vec<Segment> {
    let mut kept: Vec<Segment> = segs.iter().filter(|s| s.who != "You" || !is_echo(s, segs)).cloned().collect();
    kept.sort_by(|a, b| a.start.total_cmp(&b.start));
    kept
}

/// Echo cancellation for the mic (WebRTC AEC3): what the speakers play is the reference, and its
/// echo is removed from the mic before anything is transcribed. With headphones there is no echo
/// and the mic passes through unchanged.
struct Aec {
    apm: sonora::AudioProcessing,
    /// Speaker audio and mic audio not processed yet (16 kHz).
    render: Vec<f32>,
    capture: Vec<f32>,
    /// Speaker samples to drop before the first one is used: the speaker track opened earlier
    /// than the mic, and both must start at the same moment.
    skip_render: usize,
    /// Mic samples processed without speaker audio (the speaker recorder stalled); that much
    /// speaker audio is dropped when it arrives so the two stay in step.
    debt: usize,
    /// When the canceller's state was last written to the log.
    logged: Instant,
}

/// 10 ms at 16 kHz: the frame size AEC3 works on.
const FRAME: usize = 160;
/// Longest the mic waits for its speaker audio before going on without it (a dead speaker
/// recorder). Normally the speaker audio arrives in the same tick.
const AEC_MAX_WAIT: usize = audio::RATE as usize * 5;
/// Extra speaker audio dropped at the start so the speaker signal always leads the mic: AEC3 finds
/// an echo 0–500 ms after its reference, never before it, and each stream's start-up time is unknown.
const AEC_LEAD: usize = audio::RATE as usize / 8;

impl Aec {
    fn new(skip_render: usize) -> Self {
        let config = sonora::Config { echo_canceller: Some(sonora::config::EchoCanceller::default()), ..Default::default() };
        let apm = sonora::AudioProcessing::builder()
            .config(config)
            .capture_config(sonora::StreamConfig::new(audio::RATE, 1))
            .render_config(sonora::StreamConfig::new(audio::RATE, 1))
            .build();
        Self { apm, render: Vec::new(), capture: Vec::new(), skip_render, debt: 0, logged: Instant::now() }
    }

    /// Once a minute: whether AEC3 found the echo delay (None = not locked on, nothing cancelled).
    fn log_state(&mut self) {
        if self.logged.elapsed() < Duration::from_secs(60) {
            return;
        }
        self.logged = Instant::now();
        let st = self.apm.statistics();
        log::log(format!(
            "meeting: echo canceller delay {:?} ms, echo reduced {:.0?} dB",
            st.delay_ms,
            st.echo_return_loss_enhancement
        ));
    }

    /// New speaker and mic audio in; the mic audio with the echo removed out. `flush` (end of the
    /// meeting) returns every mic sample.
    fn process(&mut self, speakers: &[f32], mic: Vec<f32>, flush: bool) -> Vec<f32> {
        let skip = self.skip_render.min(speakers.len());
        self.skip_render -= skip;
        let speakers = &speakers[skip..];
        let late = self.debt.min(speakers.len());
        self.debt -= late;
        self.render.extend_from_slice(&speakers[late..]);
        self.capture.extend(mic);
        let (mut r, mut c) = (0usize, 0usize);
        let mut out = Vec::with_capacity(self.capture.len());
        let (mut clean, mut sink) = ([0f32; FRAME], [0f32; FRAME]);
        while self.capture.len() - c >= FRAME {
            if self.render.len() - r >= FRAME {
                let _ = self.apm.process_render_f32(&[&self.render[r..r + FRAME]], &mut [&mut sink[..]]);
                r += FRAME;
            } else if self.capture.len() - c < AEC_MAX_WAIT && !flush {
                // The speaker track is filled with silence up to the clock, so its audio for this
                // moment comes with the next tick. Running without it would let the echo through.
                break;
            } else {
                self.debt += FRAME; // the speaker recorder stalled: go on without it
            }
            let frame = &self.capture[c..c + FRAME];
            match self.apm.process_capture_f32(&[frame], &mut [&mut clean[..]]) {
                Ok(()) => out.extend_from_slice(&clean),
                Err(_) => out.extend_from_slice(frame),
            }
            c += FRAME;
        }
        if flush {
            out.extend_from_slice(&self.capture[c..]);
            c = self.capture.len();
        }
        self.capture.drain(..c);
        self.render.drain(..r);
        // Speaker audio far ahead of the mic (should not happen): keep memory bounded.
        let cap = audio::RATE as usize * 10;
        if self.render.len() > cap {
            let extra = self.render.len() - cap;
            self.render.drain(..extra);
        }
        let idle_cap = audio::RATE as usize * 2;
        if self.render.len() <= idle_cap && self.render.capacity() > idle_cap * 4 {
            self.render.shrink_to(idle_cap);
        }
        if self.capture.len() <= idle_cap && self.capture.capacity() > idle_cap * 4 {
            self.capture.shrink_to(idle_cap);
        }
        self.log_state();
        out
    }
}

impl Meeting {
    pub fn start(core: Arc<Core>, resume: Option<Resume>) -> anyhow::Result<Self> {
        let offset = resume.as_ref().map_or(0.0, |r| r.offset);
        let stamp = chrono::Local::now();
        let name = stamp.format("%Y%m%d-%H%M%S").to_string();
        let (mic_dev, keep) = {
            let s = core.settings.read();
            (s.input_device.clone(), s.keep_meeting_audio)
        };
        // Audio files only when the user asked to keep recordings; normally only the transcript stays.
        let dir = crate::settings::data_dir().join("meetings");
        if keep {
            std::fs::create_dir_all(&dir)?;
        }
        let wav = |suffix: &str| keep.then(|| dir.join(format!("{name}-{suffix}.wav")));
        // The call may play on any output (speakers, headset, dock), so listen to every one of them.
        // Silent ones cost nothing: quiet chunks are never transcribed. The default speakers go
        // first: they are the echo reference and must be recording before the mic starts.
        let default_out = audio::default_output_name();
        let mut outs: Vec<String> = audio::output_devices().into_iter().map(|o| format!("{}:{o}", audio::SYSTEM)).collect();
        let is_default = |dev: &String| default_out.as_deref().is_some_and(|d| dev.strip_prefix(audio::SYSTEM).and_then(|r| r.strip_prefix(':')) == Some(d));
        match outs.iter().position(is_default) {
            Some(p) => {
                let d = outs.remove(p);
                outs.insert(0, d);
            }
            // The default speakers by name aren't in the list: record "@system" (the default) only
            // when there is nothing else, or it records the same speakers twice.
            None if outs.is_empty() || default_out.is_none() => outs.insert(0, audio::SYSTEM.to_string()),
            None => {}
        }
        let open_them = |i: usize, dev: &str| match Track::open("Them", dev, wav(&format!("them{i}")), offset) {
            Ok(t) => Some(t),
            Err(e) => {
                log::log(format!("meeting: can't record '{dev}' ({e})"));
                None
            }
        };
        let mut them: Vec<Track> = Vec::new();
        let mut reference: Option<usize> = None;
        // The first one is the echo reference only when it is the default speakers.
        let first_is_default = outs.first().is_some_and(|d| d == audio::SYSTEM || is_default(d));
        let mut opened = 0;
        if first_is_default {
            if let Some(t) = open_them(0, &outs[0]) {
                them.push(t);
                reference = Some(0);
            }
            opened = 1;
        }
        let mic = Track::open("You", &mic_dev, wav("you"), offset)?;
        for (i, dev) in outs.iter().enumerate().skip(opened) {
            if let Some(t) = open_them(i, dev) {
                them.push(t);
            }
        }
        if them.is_empty() {
            log::log("meeting: system audio unavailable; recording the mic only");
        }
        // The speaker track started a moment before the mic: that much of it has no mic audio.
        let skip_render = match (reference, mic.rec.as_ref()) {
            (Some(i), Some(m)) => them[i]
                .rec
                .as_ref()
                .map_or(0, |r| (m.started.saturating_duration_since(r.started).as_secs_f64() * audio::RATE as f64) as usize),
            _ => 0,
        };
        let reference_name = reference.map(|_| default_out.clone().unwrap_or_else(|| "default speakers".into()));

        // The row exists from now on, so nothing said is lost if Seda or Windows stops unexpectedly.
        let (id, resumed) = match &resume {
            Some(r) => {
                core.store.set_meeting_live(r.id, true);
                (r.id, true)
            }
            None => (
                core.store
                    .try_begin_meeting(&stamp.to_rfc3339())
                    .map_err(|e| anyhow::anyhow!("Could not create meeting row: {e}"))?,
                false,
            ),
        };

        let segments = Arc::new(Mutex::new(Vec::<Segment>::new()));
        let running = Arc::new(AtomicBool::new(true));
        let appointment = Arc::new(Mutex::new(crate::smart::Appointment::default()));
        let manual_speaker = Arc::new(AtomicBool::new(false));
        let (segs, run) = (segments.clone(), running.clone());
        let core_notes = core.clone();
        log::log(format!("meeting started ({} tracks)", them.len() + 1));
        {
            let (appt, named, core_ol, run_ol, manual_ol) =
                (appointment.clone(), segments.clone(), core.clone(), running.clone(), manual_speaker.clone());
            let (user_name, email, enabled_apps) = {
                let s = core.settings.read();
                (s.user_name.clone(), s.email.clone(), s.meeting_apps.clone())
            };
            std::thread::spawn(move || {
                // Calls often start a minute or two before the scheduled calendar time, or Outlook
                // COM is slow on cold start: try immediately, fall back to a 1-on-1 call window
                // title of an ACTUALLY ACTIVE call app if Outlook is empty, then retry Outlook once after 60 s.
                let mut found = crate::outlook::current(&user_name, &email);
                if found.is_none() && run_ol.load(Ordering::SeqCst) && !manual_ol.load(Ordering::SeqCst) {
                    if let Some(person) = crate::detect::active_call_window_person(&user_name, &enabled_apps) {
                        let mut a = appt.lock();
                        if a.people.is_empty() {
                            a.people.push(person.clone());
                            let subj = a.subject.clone();
                            let people_joined = a.people.join(", ");
                            let people_meta = a.people.join(" | ");
                            let people_clone = a.people.clone();
                            drop(a);
                            {
                                let mut lines = named.lock();
                                label_segments(&mut lines, &people_clone);
                            }
                            core_ol.store.set_meeting_meta(id, &people_meta, &subj);
                            let who = crate::smart::display_name(&person);
                            log::log("meeting speaker discovered from call window");
                            let _ = core_ol.app.emit(
                                "meeting-named",
                                serde_json::json!({ "title": subj, "people": people_joined, "who": who, "template": "" }),
                            );
                        }
                    }
                }
                if found.is_none() {
                    for _ in 0..60 {
                        if !run_ol.load(Ordering::SeqCst) {
                            return;
                        }
                        std::thread::sleep(Duration::from_secs(1));
                    }
                    found = crate::outlook::current(&user_name, &email);
                }
                let Some(mut found) = found else { return };
                // Re-check after the up-to-12s Outlook lookup so a stopped meeting never emits
                // `meeting-named` onto a subsequent meeting or mutates metadata after Stop.
                if !run_ol.load(Ordering::SeqCst) {
                    return;
                }
                let keep_manual = manual_ol.load(Ordering::SeqCst);
                {
                    let mut a = appt.lock();
                    if keep_manual && !a.people.is_empty() {
                        found.people = a.people.clone();
                    }
                    *a = found.clone();
                }
                if !keep_manual {
                    let mut lines = named.lock();
                    label_segments(&mut lines, &found.people);
                }
                // Saved now, so a recovered meeting keeps its name and people too.
                core_ol.store.set_meeting_meta(id, &found.people.join(" | "), &found.subject);
                // A recurring meeting (same calendar subject) starts with the template chosen last
                // time. A choice already made for this meeting is never overridden.
                let mut template = String::new();
                if core_ol.store.meeting_template(id).is_empty() {
                    if let Some(t) = core_ol.store.template_for_subject(&found.subject, id) {
                        core_ol.store.set_meeting_template(id, &t);
                        template = t;
                    }
                }
                let who = if !keep_manual && found.people.len() == 1 {
                    crate::smart::display_name(&found.people[0])
                } else {
                    String::new()
                };
                log::log(format!("meeting named from Outlook ({} other people)", found.people.len()));
                let _ = core_ol.app.emit(
                    "meeting-named",
                    serde_json::json!({ "title": found.subject, "people": found.people.join(", "), "who": who, "template": template }),
                );
            });
        }
        let appt_for_lines = appointment.clone();
        let manual_for_lines = manual_speaker.clone();
        let worker = std::thread::spawn(move || {
            let (language, user_name) = {
                let s = core.settings.read();
                (s.language.clone(), s.user_name.clone())
            };
            let base_vocab = core.vocab();
            let mut vocab = base_vocab.clone();
            let mut vocab_people: Vec<String> = Vec::new();
            let mut speaker_state = LiveSpeakerState::new(&user_name);
            let mut clean_hints: Vec<String> = Vec::new();
            let (mut mic, them) = (mic, them);
            let mut aec = reference.map(|_| Aec::new(skip_render + AEC_LEAD));
            if let Some(dev) = &reference_name {
                log::log(format!("meeting: echo cancellation on (reference: {dev})"));
            }
            let mut add = |new: Vec<(Segment, f32)>, clean_hints: &mut Vec<String>, core: &Core| {
                let manual_locked = manual_for_lines.load(Ordering::SeqCst);
                let mut all = segs.lock();
                for (mut s, conf) in new {
                    if s.who == "You" && is_echo(&s, &all) {
                        continue;
                    }
                    // Only high-confidence, coherent multi-word sentences (stripped of ellipses) enter
                    // Whisper's rolling context hint so one garbled VoIP word never cascades.
                    let clean_hint_text = crate::asr::clean_transcript_text(&s.text);
                    if conf >= 0.78 && clean_hint_text.split_whitespace().count() >= 5 {
                        clean_hints.push(clean_hint_text);
                        if clean_hints.len() > 2 {
                            clean_hints.drain(..clean_hints.len() - 2);
                        }
                    }
                    let event = {
                        let mut appt = appt_for_lines.lock();
                        speaker_state.apply_segment(&mut s, &mut all, &mut appt, &user_name, manual_locked)
                    };
                    if let Some(ev) = event {
                        let subj = appt_for_lines.lock().subject.clone();
                        core.store.set_meeting_meta(id, &ev.people.join(" | "), &subj);
                        log::log(format!("meeting speaker discovered from speech ({} other people)", ev.people.len()));
                        let _ = core.app.emit(
                            "meeting-named",
                            serde_json::json!({
                                "title": subj,
                                "people": ev.people.join(", "),
                                "who": ev.retroactive_who.unwrap_or_default(),
                                "template": ""
                            }),
                        );
                    }
                    let _ = core.app.emit("meeting-segment", &s);
                    all.push(s);
                }
            };
            let mut them = them;
            while run.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(500));
                // Refresh Whisper's vocab once Outlook resolves meeting attendees so their names
                // are spelled accurately from that moment onward.
                let people = appt_for_lines.lock().people.clone();
                if !people.is_empty() && people != vocab_people {
                    vocab_people = people;
                    vocab = merge_vocab(&base_vocab, &vocab_people);
                }
                // Take every track's new audio at the same moment, before any transcribing (which
                // takes seconds): the echo canceller needs the speakers' audio for the same time
                // as the mic's.
                let fresh: Vec<Vec<f32>> = them.iter().map(|t| t.rec.as_ref().map(|r| r.drain()).unwrap_or_default()).collect();
                let new = mic.rec.as_ref().map(|r| r.drain()).unwrap_or_default();
                let new = match (aec.as_mut(), reference) {
                    (Some(a), Some(i)) => {
                        if fresh.len() <= 1 {
                            a.process(&fresh[i], new, false)
                        } else {
                            let mixed = mix_speaker_reference(&fresh, i);
                            a.process(&mixed, new, false)
                        }
                    }
                    _ => new,
                };
                // When configured to "auto", lock onto a clear dominant non-Latin call language
                // (e.g. Persian, Greek, Chinese) once established so Whisper never drifts into
                // English hallucination mode on faint VoIP audio (English code-switching still
                // works automatically via `prefer_english_fa` / `prefer_english_other`).
                let active_lang = if language == "auto" {
                    let all = segs.lock();
                    detect_meeting_language_lock(&all).unwrap_or("auto")
                } else {
                    language.as_str()
                };
                // "Them" first, so the echo check can see what they said.
                let hint = recent_context_hint(&appt_for_lines.lock().subject, &clean_hints);
                for (t, f) in them.iter_mut().zip(fresh) {
                    t.take(f);
                    let segs = t.transcribe(&core, active_lang, &vocab, &hint, false);
                    add(segs, &mut clean_hints, &core);
                }
                mic.take(new);
                let hint_mic = recent_context_hint(&appt_for_lines.lock().subject, &clean_hints);
                let segs = mic.transcribe(&core, active_lang, &vocab, &hint_mic, false);
                add(segs, &mut clean_hints, &core);
            }
            // The last words: stop ALL recorders FIRST (mic + every speaker) so the mic-in-use
            // indicator turns off immediately and speaker/mic AEC tails remain aligned, then transcribe.
            let final_lang = if language == "auto" {
                let all = segs.lock();
                detect_meeting_language_lock(&all).unwrap_or("auto")
            } else {
                language.as_str()
            };
            let final_hint = recent_context_hint(&appt_for_lines.lock().subject, &clean_hints);
            let mut speaker_tails: Vec<Vec<f32>> = Vec::with_capacity(them.len());
            for t in them.iter_mut() {
                if let Some(Ok(rest)) = t.rec.take().map(|r| r.stop()) {
                    speaker_tails.push(rest);
                } else {
                    speaker_tails.push(Vec::new());
                }
            }
            let mic_rest = mic.rec.take().map(|r| r.stop()).and_then(Result::ok).unwrap_or_default();
            for (mut t, rest) in them.into_iter().zip(speaker_tails.iter()) {
                t.take(rest.clone());
                let segs = t.transcribe(&core, final_lang, &vocab, &final_hint, true);
                add(segs, &mut clean_hints, &core);
                t.finish();
            }
            let speakers = match reference {
                Some(i) if i < speaker_tails.len() => mix_speaker_reference(&speaker_tails, i),
                _ => Vec::new(),
            };
            let rest = match aec.as_mut() {
                Some(a) => a.process(&speakers, mic_rest, true),
                None => mic_rest,
            };
            mic.take(rest);
            let segs = mic.transcribe(&core, final_lang, &vocab, &final_hint, true);
            add(segs, &mut clean_hints, &core);
            mic.finish();
        });
        let started = Instant::now();
        let (prev, mine, old_parts, until0) = match resume {
            Some(r) => (r.segments, r.my_notes, r.parts, r.until),
            None => (Vec::new(), String::new(), Vec::new(), 0.0),
        };
        let my_notes = Arc::new(Mutex::new(mine));
        let live_state = Arc::new(Mutex::new((old_parts, until0)));
        let checkpoint = {
            let (core, segs, run, live_state, prev, mine) =
                (core_notes.clone(), segments.clone(), running.clone(), live_state.clone(), prev.clone(), my_notes.clone());
            std::thread::spawn(move || {
                let mut last = Instant::now();
                let mut last_seg_count = usize::MAX;
                let mut last_parts_count = usize::MAX;
                let mut last_notepad = String::new();
                while run.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(250));
                    if last.elapsed() < CHECKPOINT_EVERY {
                        continue;
                    }
                    last = Instant::now();
                    let secs = offset as f64 + started.elapsed().as_secs_f64();
                    let cur_segs = segs.lock().len();
                    let (cur_parts, parts_snapshot) = {
                        let st = live_state.lock();
                        (st.0.len(), st.clone())
                    };
                    let notepad = mine.lock().clone();
                    // Avoid O(N^2) clean_transcript + full JSON serialization on silent/unchanged ticks.
                    if cur_segs == last_seg_count && cur_parts == last_parts_count && notepad == last_notepad {
                        core.store.touch_meeting_live(id, secs);
                        continue;
                    }
                    last_seg_count = cur_segs;
                    last_parts_count = cur_parts;
                    last_notepad = notepad.clone();
                    let all: Vec<Segment> = prev.iter().cloned().chain(segs.lock().iter().cloned()).collect();
                    let transcript = serde_json::to_string(&clean_transcript(&all)).unwrap_or_default();
                    let parts_json = serde_json::json!({ "parts": parts_snapshot.0, "until": parts_snapshot.1 }).to_string();
                    core.store.checkpoint_meeting(id, secs, &transcript, &notepad, &parts_json);
                }
            })
        };
        let handle = {
            let (segs, run, live_state, prev) = (segments.clone(), running.clone(), live_state.clone(), prev.clone());
            let appt_for_notes = appointment.clone();
            std::thread::spawn(move || {
                let mut retry_after: Option<Instant> = None;
                while run.load(Ordering::SeqCst) {
                    // Short sleeps: Stop waits for this thread.
                    std::thread::sleep(Duration::from_secs(2));
                    if retry_after.is_some_and(|t| Instant::now() < t) {
                        continue;
                    }
                    let from = live_state.lock().1;
                    let elapsed = offset + started.elapsed().as_secs_f32();
                    // A minute of slack so the stretch's last sentences are transcribed first.
                    if elapsed < from + WINDOW_SECS + 60.0 || !run.load(Ordering::SeqCst) {
                        continue;
                    }
                    // Earlier session (if resumed) + what's been said now: stretches not covered yet get notes.
                    let all: Vec<Segment> = prev.iter().cloned().chain(segs.lock().iter().cloned()).collect();
                    // Don't waste GPU time on Part 1 during a call under ~45 min that will fit in
                    // single-pass holistic notes at Stop; wait until we're near the single-pass budget.
                    if from == 0.0 && elapsed < 45.0 * 60.0 {
                        let total_chars: usize = all.iter().map(|s| s.text.chars().count() + 16).sum();
                        let budget = if is_dense_script_segs(&all) { SINGLE_PASS_CHARS_DENSE } else { SINGLE_PASS_CHARS };
                        if total_chars < budget * 8 / 10 {
                            continue;
                        }
                    }
                    let chunk = window(&all, from, from + WINDOW_SECS);
                    if !chunk.is_empty() {
                        let t = Instant::now();
                        let user = core_notes.settings.read().user_name.clone();
                        let appt = appt_for_notes.lock().clone();
                        let roster = analyze_participants(&all, &user, &appt.people);
                        let vocab = merge_vocab(&core_notes.vocab(), &roster.others);
                        let body = with_participants(&transcript_for_llm_named(&chunk, &roster), &appt.subject, &roster);
                        let note = core_notes.llm.lock().as_mut().map(|l| l.meeting_part(&body, main_language(&chunk), &roster.me_display, &vocab));
                        match note {
                            Some(Ok(n)) => {
                                let mut st = live_state.lock();
                                st.0.push(n);
                                st.1 = from + WINDOW_SECS;
                                log::log(format!("meeting notes: part {} written during the meeting in {:.0}s", st.0.len(), t.elapsed().as_secs_f32()));
                                retry_after = None;
                                continue;
                            }
                            Some(Err(e)) => {
                                log::log(format!("meeting notes: part failed ({e}); backing off 30s"));
                                retry_after = Some(Instant::now() + Duration::from_secs(30));
                                continue;
                            }
                            None => {
                                retry_after = Some(Instant::now() + Duration::from_secs(15));
                                continue;
                            }
                        }
                    }
                    live_state.lock().1 = from + WINDOW_SECS;
                }
            })
        };
        let live = LiveNotes { state: live_state, handle: Some(handle) };
        Ok(Self { started, segments, my_notes, running, worker, checkpoint, live, id, resumed, offset, prev, appointment, manual_speaker })
    }

    /// Manually rename a remote speaker during a live meeting (e.g. clicking "Other person" or a
    /// guessed name in the live chat). Locks auto-discovery from overwriting the user's choice,
    /// retroactively updates existing segments, persists metadata, and notifies the UI.
    pub fn rename_speaker(&self, core: &Core, name: &str, from: Option<&str>) -> Result<String, String> {
        let clean: String = name
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(60)
            .collect();
        if clean.is_empty() {
            return Err("Speaker name cannot be empty.".into());
        }
        let short = crate::smart::display_name(&clean);
        if short.is_empty() {
            return Err("Speaker name cannot be empty.".into());
        }
        self.manual_speaker.store(true, Ordering::SeqCst);
        let (subj, people_joined, people_meta, replace_from) = {
            let mut appt = self.appointment.lock();
            let mut segs = self.segments.lock();
            let replace_from = if appt.people.len() <= 1 {
                appt.people = vec![clean.clone()];
                for s in segs.iter_mut() {
                    if s.who != "You" {
                        s.who = short.clone();
                    }
                }
                "*".to_string()
            } else {
                let target = from.map(str::trim).filter(|f| !f.is_empty()).unwrap_or("Them");
                for s in segs.iter_mut() {
                    if s.who == target {
                        s.who = short.clone();
                    }
                }
                if target != "Them" {
                    if let Some(slot) = appt.people.iter_mut().find(|p| crate::smart::display_name(p).eq_ignore_ascii_case(target)) {
                        *slot = clean.clone();
                    } else if !appt.people.iter().any(|p| p.eq_ignore_ascii_case(&clean)) {
                        appt.people.push(clean.clone());
                    }
                } else if !appt.people.iter().any(|p| p.eq_ignore_ascii_case(&clean)) {
                    appt.people.push(clean.clone());
                }
                target.to_string()
            };
            (appt.subject.clone(), appt.people.join(", "), appt.people.join(" | "), replace_from)
        };
        core.store.set_meeting_meta(self.id, &people_meta, &subj);
        let _ = core.app.emit(
            "meeting-named",
            serde_json::json!({
                "title": subj,
                "people": people_joined,
                "who": short,
                "replace_from": replace_from,
                "template": ""
            }),
        );
        Ok(short)
    }

    /// Fast, non-blocking snapshot used on Tray Quit / updater exit: signals worker threads to
    /// stop and returns `(full_combined_transcript, notepad, elapsed_secs, has_new_segments)` so
    /// the prior half of a resumed meeting is NEVER wiped on exit.
    pub fn snapshot_for_quit(&self) -> (Vec<Segment>, String, f64, bool) {
        self.running.store(false, Ordering::SeqCst);
        let cur = self.segments.lock().clone();
        let has_new = !cur.is_empty();
        let combined: Vec<Segment> = self.prev.iter().cloned().chain(cur).collect();
        let secs = self.offset as f64 + self.started.elapsed().as_secs_f64();
        let notepad = self.my_notes.lock().clone();
        (clean_transcript(&combined), notepad, secs, has_new)
    }

    /// Stops recording; returns the full transcript in time order, the notes written so far, and
    /// the final resolved appointment (including any speaker discovered in the final tail).
    pub fn stop(self) -> (Vec<Segment>, LiveNotes, crate::smart::Appointment) {
        self.running.store(false, Ordering::SeqCst);
        let _ = self.worker.join();
        // The final save comes after this, so an older checkpoint must not land on top of it.
        let _ = self.checkpoint.join();
        // A resumed meeting: the earlier transcript plus what was said now.
        let segs: Vec<Segment> = self.prev.iter().cloned().chain(self.segments.lock().iter().cloned()).collect();
        let appt = self.appointment.lock().clone();
        // Live, a "You" line can arrive before the "Them" line it echoes: check again with everything.
        (clean_transcript(&segs), self.live, appt)
    }
}

fn label_segments(segments: &mut [Segment], people: &[String]) {
    if people.len() != 1 {
        return;
    }
    for seg in segments {
        seg.who = crate::smart::label_who(&seg.who, people);
    }
}

/// Live speaker attribution state machine: upgrades `"Them"` to real names as soon as someone
/// introduces themselves or is greeted, tracks the user's own spoken aliases so the client is
/// NEVER named after the user, and attributes turns in multi-speaker calls.
#[derive(Default)]
struct LiveSpeakerState {
    active_remote: Option<(String, f32)>,
    addressed_remote: Option<(String, f32)>,
    my_aliases: Vec<String>,
}

struct SpeakerEvent {
    people: Vec<String>,
    retroactive_who: Option<String>,
}

impl LiveSpeakerState {
    fn new(user_name: &str) -> Self {
        let mut st = Self::default();
        st.add_my_alias(user_name);
        st
    }

    fn add_my_alias(&mut self, alias: &str) {
        let clean = alias.trim();
        if clean.is_empty() {
            return;
        }
        if !self.my_aliases.iter().any(|a| a.eq_ignore_ascii_case(clean)) {
            self.my_aliases.push(clean.to_string());
        }
        let first = crate::smart::display_name(clean);
        if !first.is_empty() && !self.my_aliases.iter().any(|a| a.eq_ignore_ascii_case(&first)) {
            self.my_aliases.push(first);
        }
    }

    fn canonical_in(name: &str, people: &[String]) -> Option<String> {
        people.iter().find_map(|p| {
            let short = crate::smart::display_name(p);
            short.eq_ignore_ascii_case(name).then_some(short)
        })
    }

    fn apply_segment(
        &mut self,
        seg: &mut Segment,
        prior: &mut [Segment],
        appt: &mut crate::smart::Appointment,
        my_name: &str,
        manual_locked: bool,
    ) -> Option<SpeakerEvent> {
        self.add_my_alias(my_name);
        let raw_who = seg.who.clone();
        let seg_end = seg.end.max(seg.start);
        // Learn the user's own spoken name/nickname first so it can NEVER be assigned to "Them"!
        if let Some(mine) = crate::smart::discover_my_name(&raw_who, &seg.text) {
            self.add_my_alias(&mine);
        }
        let discovered = crate::smart::discover_spoken_name_excluding(&raw_who, &seg.text, &self.my_aliases);

        if appt.people.is_empty() {
            if !manual_locked {
                if let Some(sn) = discovered {
                    appt.people.push(sn.name.clone());
                    for p in prior.iter_mut() {
                        if p.who == "Them" {
                            p.who = sn.name.clone();
                        }
                    }
                    if raw_who == "Them" {
                        seg.who = sn.name.clone();
                        self.active_remote = Some((sn.name.clone(), seg_end));
                    }
                    return Some(SpeakerEvent {
                        people: appt.people.clone(),
                        retroactive_who: Some(sn.name),
                    });
                }
            }
            return None;
        }

        if appt.people.len() == 1 {
            let single = crate::smart::display_name(&appt.people[0]);
            if raw_who == "Them" {
                if !manual_locked {
                    if let Some(sn) = discovered {
                        if sn.self_intro && !sn.name.eq_ignore_ascii_case(&single) {
                            appt.people.push(sn.name.clone());
                            seg.who = sn.name.clone();
                            self.active_remote = Some((sn.name, seg_end));
                            return Some(SpeakerEvent {
                                people: appt.people.clone(),
                                retroactive_who: None,
                            });
                        }
                    }
                }
                if !single.is_empty() {
                    seg.who = single.clone();
                    self.active_remote = Some((single, seg_end));
                }
            }
            return None;
        }

        // Multi-speaker call (2+ known people)
        if raw_who == "You" {
            if let Some(target) = crate::smart::addressed_attendee(&seg.text, &appt.people) {
                self.addressed_remote = Some((target, seg_end));
            }
            return None;
        }

        // Remote turn on a multi-speaker call
        if let Some(sn) = discovered {
            if sn.self_intro {
                if let Some(canon) = Self::canonical_in(&sn.name, &appt.people) {
                    seg.who = canon.clone();
                    self.active_remote = Some((canon, seg_end));
                    self.addressed_remote = None;
                    return None;
                }
                if !manual_locked {
                    appt.people.push(sn.name.clone());
                    seg.who = sn.name.clone();
                    self.active_remote = Some((sn.name, seg_end));
                    self.addressed_remote = None;
                    return Some(SpeakerEvent {
                        people: appt.people.clone(),
                        retroactive_who: None,
                    });
                }
            }
        }
        if let Some((target, at)) = &self.addressed_remote {
            if seg.start >= *at - 1.0 && seg.start - *at <= 6.0 {
                let who = target.clone();
                seg.who = who.clone();
                self.active_remote = Some((who, seg_end));
                self.addressed_remote = None;
                return None;
            }
        }
        if let Some((active, at)) = &self.active_remote {
            if seg.start >= *at - 1.0 && seg.start - *at <= 12.0 {
                seg.who = active.clone();
                self.active_remote = Some((active.clone(), seg_end));
                return None;
            }
        }
        // Ambiguous remote speaker in a group call: stays "Them".
        None
    }
}

/// Pre-LLM speaker & participant roster derived deterministically from hardware tracks,
/// `settings.user_name`, calendar/manual attendees, and verified spoken introductions.
#[derive(Clone, Debug, Default)]
pub struct ParticipantRoster {
    /// Display name for the user (microphone track), e.g. "Moe Mobasheri" or "Moe", or "" if unknown.
    pub me_display: String,
    /// Short name / full name / spoken aliases of the user that must NEVER be used for the client.
    pub my_aliases: Vec<String>,
    /// Verified remote speaker names (other side of the call), never containing any user alias.
    pub others: Vec<String>,
}

impl ParticipantRoster {
    fn is_me_alias(&self, candidate: &str) -> bool {
        let low = candidate.trim().to_lowercase();
        if low.is_empty() {
            return false;
        }
        self.my_aliases.iter().any(|a| {
            let al = a.to_lowercase();
            al == low || crate::smart::display_name(a).eq_ignore_ascii_case(&low)
        })
    }

    pub fn me_tag(&self) -> String {
        if self.me_display.is_empty() {
            "Me".to_string()
        } else {
            format!("{} (Me)", self.me_display)
        }
    }

    fn remote_tag(&self, seg_who: &str) -> String {
        let trimmed = seg_who.trim();
        // Scrub any leaked user alias on a remote segment back to "Other speaker".
        if trimmed.is_empty() || trimmed == "Them" || self.is_me_alias(trimmed) {
            if self.others.len() == 1 {
                let short = crate::smart::display_name(&self.others[0]);
                if !short.is_empty() {
                    return format!("{short} (Other speaker)");
                }
            }
            return "Other speaker".to_string();
        }
        format!("{trimmed} (Other speaker)")
    }
}

/// Analyze a transcript + metadata BEFORE calling the LLM so every speaker role is unmistakable
/// and the user's own name can NEVER leak onto the client/other speaker.
pub fn analyze_participants(segs: &[Segment], user_name: &str, others: &[String]) -> ParticipantRoster {
    let mut my_aliases: Vec<String> = Vec::new();
    let mut push_alias = |s: &str| {
        let clean = s.trim();
        if clean.is_empty() {
            return;
        }
        if !my_aliases.iter().any(|a| a.eq_ignore_ascii_case(clean)) {
            my_aliases.push(clean.to_string());
        }
        let first = crate::smart::display_name(clean);
        if !first.is_empty() && !my_aliases.iter().any(|a| a.eq_ignore_ascii_case(&first)) {
            my_aliases.push(first);
        }
    };
    push_alias(user_name);
    for seg in segs {
        if let Some(mine) = crate::smart::discover_my_name(&seg.who, &seg.text) {
            push_alias(&mine);
        }
    }
    let me_display = if !user_name.trim().is_empty() {
        user_name.trim().to_string()
    } else {
        my_aliases.first().cloned().unwrap_or_default()
    };

    let mut clean_others: Vec<String> = Vec::new();
    let is_alias = |cand: &str, aliases: &[String]| {
        let low = cand.trim().to_lowercase();
        let cand_first = crate::smart::display_name(cand).to_lowercase();
        aliases.iter().any(|a| {
            let al = a.to_lowercase();
            al == low || (!cand_first.is_empty() && al == cand_first)
        })
    };
    for p in others {
        let trimmed = p.trim();
        if !trimmed.is_empty()
            && !is_alias(trimmed, &my_aliases)
            && !clean_others.iter().any(|e| e.eq_ignore_ascii_case(trimmed))
        {
            clean_others.push(trimmed.to_string());
        }
    }
    // Also recover any verified spoken remote name if `others` was empty (e.g. Rewrite on older call).
    if clean_others.is_empty() {
        for seg in segs {
            if let Some(sn) = crate::smart::discover_spoken_name_excluding(&seg.who, &seg.text, &my_aliases) {
                if !is_alias(&sn.name, &my_aliases) && !clean_others.iter().any(|e| e.eq_ignore_ascii_case(&sn.name)) {
                    clean_others.push(sn.name);
                }
            }
        }
    }
    ParticipantRoster { me_display, my_aliases, others: clean_others }
}

/// Prepend an explicit participant roster + calendar title right above the transcript so even
/// small local models (2B–4B) never confuse the user with the client or invent bogus names.
pub fn with_participants(transcript: &str, subject: &str, roster: &ParticipantRoster) -> String {
    let mut header = String::new();
    let subject = subject.trim();
    if !subject.is_empty() {
        header.push_str(&format!("Calendar title: {subject}\n"));
    }
    header.push_str("Participants (from separate microphone vs. call-audio tracks — trust these speaker labels strictly):\n");
    if roster.me_display.is_empty() {
        header.push_str("- Me (microphone track): the person running Seda.\n");
    } else {
        header.push_str(&format!(
            "- {} (Me — microphone track): the person running Seda. NEVER assign this name to the client or other speaker.\n",
            roster.me_display
        ));
    }
    match roster.others.as_slice() {
        [] => header.push_str(
            "- Other speaker (call-audio track): real name NOT confirmed. Do NOT guess a name from garbled words or slang; refer to them by role (e.g. client/caller) and omit any person's name from the title unless unmistakably stated.\n\n",
        ),
        [one] => header.push_str(&format!(
            "- {one} (Other speaker — call-audio track): the person on the other end of the call.\n\n"
        )),
        many => header.push_str(&format!(
            "- Other speakers (call-audio track): {}. Attribute a specific name only when the transcript makes it clear who spoke.\n\n",
            many.join(", ")
        )),
    }
    format!("{header}{transcript}")
}

/// Coalesced transcript with explicit role-locked speaker tags (`Moe (Me):` / `Nikos (Other speaker):`
/// / `Other speaker:`) and ellipsis/noise scrubbing so even older transcripts rewrite cleanly.
pub fn transcript_for_llm_named(segs: &[Segment], roster: &ParticipantRoster) -> String {
    let mut turns: Vec<(String, f32, f32, String)> = Vec::new();
    for s in segs {
        let text = crate::asr::clean_transcript_text(&s.text);
        if text.is_empty() {
            continue;
        }
        let label = if s.who == "You" { roster.me_tag() } else { roster.remote_tag(&s.who) };
        let end = s.end.max(s.start);
        let merge = turns.last().is_some_and(|(who, _, prev_end, body)| {
            who == &label && (s.start - *prev_end) <= 6.0 && body.chars().count() + text.chars().count() + 1 <= 500
        });
        if merge {
            let last = turns.last_mut().unwrap();
            last.2 = last.2.max(end);
            last.3.push(' ');
            last.3.push_str(&text);
        } else {
            turns.push((label, s.start, end, text));
        }
    }
    turns
        .into_iter()
        .map(|(who, start, _, text)| format!("[{:02}:{:02}] {}: {}", start as u32 / 60, start as u32 % 60, who, text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The finished notes: short-to-medium meetings in one pass; long ones from the part notes written
/// during the meeting (live) plus notes for whatever is left, merged. Without live (Rewrite) every
/// part is written now.
/// Returns the notes and the part notes behind them (with the meeting time they cover), which are
/// saved so a resumed meeting can reuse them.
#[allow(clippy::too_many_arguments)]
pub fn write_notes(
    core: &Core,
    segs: &[Segment],
    live: Option<LiveNotes>,
    my_notes: &str,
    subject: &str,
    others: &[String],
    template: &crate::templates::Template,
) -> anyhow::Result<(String, Vec<String>, f32)> {
    let (mut parts, from) = match live {
        Some(mut l) => {
            if let Some(h) = l.handle.take() {
                let _ = h.join(); // a part may still be in progress
            }
            l.state.lock().clone()
        }
        None => (Vec::new(), 0.0),
    };
    let user = core.settings.read().user_name.clone();
    let roster = analyze_participants(segs, &user, others);
    let vocab = merge_vocab(&core.vocab(), &roster.others);
    let language = main_language(segs);
    let end = segs
        .iter()
        .map(|s| {
            let a = if s.start.is_finite() && s.start >= 0.0 { s.start } else { 0.0 };
            let b = if s.end.is_finite() && s.end >= 0.0 { s.end } else { 0.0 };
            a.max(b)
        })
        .fold(0.0f32, f32::max)
        .min(86_400.0);
    let minutes = (end / 60.0).round() as u32;
    let full = with_participants(&transcript_for_llm_named(segs, &roster), subject, &roster);
    // One note from the whole call, including a resume. Saved part notes are only for a long call
    // that does not fit in one pass. A short resume must not keep the thin notes from the first half.
    let single = if is_dense_script_str(&full) { SINGLE_PASS_CHARS_DENSE } else { SINGLE_PASS_CHARS };
    if full.chars().count() <= single {
        let mut guard = core.llm.lock();
        let llm = guard.as_mut().ok_or_else(|| anyhow::anyhow!("the writing AI isn't running"))?;
        return Ok((llm.meeting_single(&full, language, my_notes, &roster.me_display, &vocab, minutes, template)?, Vec::new(), 0.0));
    }
    // Acquire `core.llm` per individual HTTP step so dictations, Fix, Ask, and settings toggles are
    // not starved for 10-30 minutes across a long multi-part meeting. Use a bounded integer window
    // index so extreme/corrupt f32 timestamps cannot stall `a += WINDOW_SECS` or trigger an LLM storm.
    const MAX_NOTE_PARTS: usize = 144; // 24 hours of 10-minute windows
    let start_from = if from.is_finite() && from >= 0.0 { from.min(end) } else { 0.0 };
    for idx in 0..MAX_NOTE_PARTS {
        let a = start_from + (idx as f32) * WINDOW_SECS;
        if a > end {
            break;
        }
        let chunk = window(segs, a, a + WINDOW_SECS);
        if !chunk.is_empty() {
            log::log(format!("meeting notes: part {}", parts.len() + 1));
            let body = with_participants(&transcript_for_llm_named(&chunk, &roster), subject, &roster);
            let mut guard = core.llm.lock();
            let llm = guard.as_mut().ok_or_else(|| anyhow::anyhow!("the writing AI isn't running"))?;
            parts.push(llm.meeting_part(&body, language, &roster.me_display, &vocab)?);
        }
    }
    log::log(format!("meeting notes: merging {} parts", parts.len()));
    let notes = {
        let mut guard = core.llm.lock();
        let llm = guard.as_mut().ok_or_else(|| anyhow::anyhow!("the writing AI isn't running"))?;
        llm.meeting_merge(&parts, language, my_notes, &roster.me_display, &vocab, minutes, template)?
    };
    // Covered up to where the talk actually ended, so a resumed meeting's new words start a new stretch.
    Ok((notes, parts, end))
}

/// Test builds: the part notes a real meeting would have written while it was going (every full
/// 10-minute stretch except the last), so the end-of-meeting wait can be measured on its own.
#[allow(dead_code)] // used by test builds only
pub fn simulate_live(core: &Core, segs: &[Segment]) -> LiveNotes {
    let end = segs.iter().map(|s| s.end.max(s.start)).fold(0.0f32, f32::max);
    let (mut parts, mut from) = (Vec::new(), 0.0f32);
    while from + WINDOW_SECS + 60.0 <= end {
        let chunk = window(segs, from, from + WINDOW_SECS);
        if let Some(Ok(n)) = core.llm.lock().as_mut().map(|l| l.meeting_part(&transcript_for_llm(&chunk), main_language(&chunk), "", &[])) {
            parts.push(n);
        }
        from += WINDOW_SECS;
    }
    LiveNotes { state: Arc::new(Mutex::new((parts, from))), handle: None }
}

impl LiveNotes {
    /// Part notes saved with a meeting (a recovered one), so they aren't written again.
    pub fn from_saved(parts: Vec<String>, until: f32) -> Self {
        Self { state: Arc::new(Mutex::new((parts, until))), handle: None }
    }
}

/// "[03:12] Them: …" lines, one per raw segment.
pub fn transcript_text(segs: &[Segment]) -> String {
    segs.iter()
        .map(|s| format!("[{:02}:{:02}] {}: {}", s.start as u32 / 60, s.start as u32 % 60, s.who, s.text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Coalesced transcript for the LLM: merges consecutive lines from the same speaker separated by
/// brief pauses (<= 5 s, up to 400 chars per turn) so sentences read naturally and ~25% more talk
/// fits into single-pass notes without repetitive timestamps.
pub fn transcript_for_llm(segs: &[Segment]) -> String {
    let mut turns: Vec<(String, f32, f32, String)> = Vec::new();
    for s in segs {
        let text = s.text.trim();
        if text.is_empty() {
            continue;
        }
        let end = s.end.max(s.start);
        let merge = turns.last().is_some_and(|(who, _, prev_end, body)| {
            who == &s.who && (s.start - *prev_end) <= 5.0 && body.chars().count() + text.chars().count() + 1 <= 400
        });
        if merge {
            let last = turns.last_mut().unwrap();
            last.2 = last.2.max(end);
            last.3.push(' ');
            last.3.push_str(text);
        } else {
            turns.push((s.who.clone(), s.start, end, text.to_string()));
        }
    }
    turns
        .into_iter()
        .map(|(who, start, _, text)| format!("[{:02}:{:02}] {}: {}", start as u32 / 60, start as u32 % 60, who, text))
        .collect::<Vec<_>>()
        .join("\n")
}

fn merge_vocab(base: &[String], people: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(base.len() + people.len());
    let mut seen = HashSet::new();
    for name in people.iter().chain(base.iter()) {
        let trimmed = name.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Build a concise rolling topic + recent high-confidence speech hint for Whisper's `initial_prompt`.
fn recent_context_hint(subject: &str, clean_hints: &[String]) -> String {
    let mut parts = Vec::new();
    let subj = subject.trim();
    if !subj.is_empty() {
        parts.push(subj.to_string());
    }
    if !clean_hints.is_empty() {
        parts.push(clean_hints.join(" "));
    }
    parts.join(". ")
}

/// Mix all active speaker loopback tracks into one mono AEC3 reference aligned to the primary
/// speaker track length, so echo is cancelled even when a call plays on a secondary dock/speaker.
fn mix_speaker_reference(tracks: &[Vec<f32>], primary: usize) -> Vec<f32> {
    let len = tracks.get(primary).map_or(0, Vec::len);
    if len == 0 {
        return Vec::new();
    }
    let mut mixed = tracks[primary].clone();
    for (idx, t) in tracks.iter().enumerate() {
        if idx == primary || t.is_empty() {
            continue;
        }
        let n = len.min(t.len());
        for k in 0..n {
            mixed[k] = (mixed[k] + t[k]).clamp(-1.0, 1.0);
        }
    }
    mixed
}

fn is_dense_script_char(c: char) -> bool {
    matches!(
        c,
        '\u{0370}'..='\u{03FF}' // Greek
            | '\u{1F00}'..='\u{1FFF}' // Greek Extended
            | '\u{0400}'..='\u{04FF}' // Cyrillic
            | '\u{0590}'..='\u{06FF}' // Hebrew, Arabic, Persian
            | '\u{0900}'..='\u{0D7F}' // Indic scripts (Devanagari, etc.)
            | '\u{0E00}'..='\u{0E7F}' // Thai
            | '\u{3040}'..='\u{30FF}' // Japanese Kana
            | '\u{3400}'..='\u{9FFF}' // CJK
            | '\u{AC00}'..='\u{D7AF}' // Korean Hangul
    )
}

pub(crate) fn is_dense_script_str(s: &str) -> bool {
    let (mut dense, mut total) = (0usize, 0usize);
    for c in s.chars() {
        if c.is_alphabetic() {
            total += 1;
            if is_dense_script_char(c) {
                dense += 1;
            }
        }
    }
    total > 0 && dense * 4 >= total
}

fn is_dense_script_segs(segs: &[Segment]) -> bool {
    let (mut dense, mut total) = (0usize, 0usize);
    for c in segs.iter().flat_map(|s| s.text.chars()) {
        if c.is_alphabetic() {
            total += 1;
            if is_dense_script_char(c) {
                dense += 1;
            }
        }
    }
    total > 0 && dense * 4 >= total
}

/// Detect a clear dominant non-Latin call language over the recent segments so `language = "auto"`
/// locks onto Persian/Greek/Chinese/Arabic/etc. instead of randomly drifting into English
/// hallucination mode on faint VoIP audio (English code-switching still works automatically).
fn detect_meeting_language_lock(segs: &[Segment]) -> Option<&'static str> {
    if segs.len() < 4 {
        return None;
    }
    let window_start = segs.len().saturating_sub(14);
    let recent = &segs[window_start..];
    let dense_letters: usize = recent
        .iter()
        .flat_map(|s| s.text.chars())
        .filter(|&c| is_dense_script_char(c))
        .count();
    if dense_letters < 100 {
        return None;
    }
    match main_language(recent)? {
        "Persian" => Some("fa"),
        "Greek" => Some("el"),
        "Chinese" => Some("zh"),
        "Arabic" => Some("ar"),
        "Japanese" => Some("ja"),
        "Korean" => Some("ko"),
        "Russian" => Some("ru"),
        "Hindi" => Some("hi"),
        "Hebrew" => Some("he"),
        _ => None,
    }
}

/// Detect the dominant non-Latin language of a transcript accurately (distinguishing Persian from
/// Arabic, plus Greek/CJK/Korean/Russian/Hindi/Hebrew). Returns None for Latin-script languages so
/// the model preserves Spanish, French, German, English, etc. natively without bias.
pub fn main_language(segs: &[Segment]) -> Option<&'static str> {
    let (mut arabic_script, mut persian_clues, mut arabic_clues) = (0usize, 0usize, 0usize);
    let (mut greek, mut cjk, mut kana, mut hangul, mut cyrillic, mut devanagari, mut hebrew, mut latin) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    for c in segs.iter().flat_map(|s| s.text.chars()) {
        match c {
            '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}' => greek += 1,
            '\u{067E}' | '\u{0686}' | '\u{0698}' | '\u{06AF}' | '\u{06A9}' | '\u{06CC}' => {
                arabic_script += 1;
                persian_clues += 1;
            }
            '\u{0643}' | '\u{064A}' | '\u{0629}' | '\u{0649}' => {
                arabic_script += 1;
                arabic_clues += 1;
            }
            '\u{0600}'..='\u{06FF}' => arabic_script += 1,
            '\u{3040}'..='\u{30FF}' => kana += 1,
            '\u{3400}'..='\u{9FFF}' => cjk += 1,
            '\u{AC00}'..='\u{D7AF}' => hangul += 1,
            '\u{0400}'..='\u{04FF}' => cyrillic += 1,
            '\u{0900}'..='\u{097F}' => devanagari += 1,
            '\u{0590}'..='\u{05FF}' => hebrew += 1,
            c if c.is_ascii_alphabetic() => latin += 1,
            _ => {}
        }
    }
    let non_latin_max = [greek, arabic_script, kana + cjk, hangul, cyrillic, devanagari, hebrew].into_iter().max().unwrap_or(0);
    if non_latin_max <= latin || non_latin_max == 0 {
        return None;
    }
    if greek == non_latin_max {
        return Some("Greek");
    }
    if arabic_script == non_latin_max {
        // Persian uses پ چ ژ گ ک ی and ZWNJ; Arabic uses ك ي ة ى without Persian-specific letters.
        if arabic_clues > persian_clues * 2 {
            return Some("Arabic");
        }
        return Some("Persian");
    }
    if kana + cjk == non_latin_max {
        return Some(if kana > 0 { "Japanese" } else { "Chinese" });
    }
    if hangul == non_latin_max {
        return Some("Korean");
    }
    if cyrillic == non_latin_max {
        return Some("Russian");
    }
    if devanagari == non_latin_max {
        return Some("Hindi");
    }
    if hebrew == non_latin_max {
        return Some("Hebrew");
    }
    None
}
fn is_cjk_char(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}')
}

/// The words of a text that count for matching a question: folded (so Arabic yeh, a missing ZWNJ
/// or harakat don't matter), longer than two letters (or CJK characters, which fold individually).
pub fn word_set(t: &str) -> HashSet<String> {
    crate::search::fold(t)
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
        .filter(|w| w.chars().count() > 2 || w.chars().any(is_cjk_char))
        .collect()
}

/// The best `window`-line stretches of `lines` for these words, in time order, within `budget`
/// characters. `pad`: also take stretches that share no word (the per-meeting Ask fills its budget).
fn pick_windows(lines: &[String], words: &HashSet<String>, budget: usize, window: usize, pad: bool) -> String {
    let stretch = |i: usize| &lines[i..(i + window).min(lines.len())];
    let mut windows: Vec<(usize, usize)> = (0..lines.len()).step_by(window.max(1)).map(|i| (i, words.intersection(&word_set(&stretch(i).join(" "))).count())).collect();
    if !pad {
        windows.retain(|w| w.1 > 0);
    }
    windows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut keep = Vec::new();
    let mut used = 0;
    for &(i, _) in &windows {
        let chunk = stretch(i).join("\n");
        if used + chunk.chars().count() > budget {
            continue;
        }
        used += chunk.chars().count();
        keep.push((i, chunk));
    }
    if keep.is_empty() && !pad {
        // Not even one stretch fits: the lines of the best one that do, best line first (cut to the
        // budget when it alone is too long), in time order.
        if let Some(&(i, _)) = windows.first() {
            let lines = stretch(i);
            let mut order: Vec<usize> = (0..lines.len()).collect();
            order.sort_by_key(|j| std::cmp::Reverse(words.intersection(&word_set(&lines[*j])).count()));
            let mut picked: Vec<(usize, String)> = Vec::new();
            for j in order {
                let n = lines[j].chars().count() + 1;
                if used + n <= budget {
                    used += n;
                    picked.push((j, lines[j].clone()));
                } else if picked.is_empty() {
                    picked.push((j, lines[j].chars().take(budget).collect()));
                    break;
                }
            }
            picked.sort();
            keep.push((i, picked.into_iter().map(|(_, l)| l).collect::<Vec<_>>().join("\n")));
        }
    }
    keep.sort();
    keep.into_iter().map(|(_, c)| c).collect::<Vec<_>>().join("\n…\n")
}

/// What the Ask box sends the AI: the notes plus the transcript. A long transcript doesn't fit,
/// so then only the stretches that share the most words with the question go in (in time order).
pub fn ask_context(title: &str, notes: &str, segs: &[Segment], question: &str) -> String {
    let budget: usize = if is_dense_script_segs(segs) { 6_500 } else { 9_000 };
    let lines: Vec<String> = transcript_for_llm(segs).lines().map(str::to_string).collect();
    let total: usize = lines.iter().map(|l| l.chars().count() + 1).sum();
    let picked = if total <= budget { lines.join("\n") } else { pick_windows(&lines, &word_set(question), budget, 12, true) };
    format!("# Meeting notes: {title}\n{notes}\n\n# Transcript\n{picked}")
}

/// The notes of one meeting within `budget` characters: all of them when they fit, else the
/// `## ` sections that share the most words with the question (+3 for the section the question's
/// intent asks for), in their original order, the last one cut at a line end.
fn pick_notes(notes: &str, words: &HashSet<String>, intent: Option<crate::search::Intent>, budget: usize) -> String {
    use crate::search::Intent;
    use crate::templates::Kind;
    let notes = notes.trim();
    if notes.chars().count() <= budget {
        return notes.to_string();
    }
    let mut sections: Vec<Vec<&str>> = Vec::new();
    for line in notes.lines() {
        if line.starts_with("## ") || sections.is_empty() {
            sections.push(Vec::new());
        }
        if let Some(last) = sections.last_mut() {
            last.push(line);
        }
    }
    let wanted = intent.map(|i| match i {
        Intent::NextSteps => Kind::NextSteps,
        Intent::Decisions => Kind::Decisions,
        Intent::Open => Kind::OpenQuestions,
    });
    let scored: Vec<(usize, usize)> = sections
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let heading = s.first().and_then(|l| l.strip_prefix("## ")).unwrap_or("");
            let bonus = if wanted.is_some() && crate::templates::kind_of(heading) == wanted { 3 } else { 0 };
            (i, words.intersection(&word_set(&s.join(" "))).count() + bonus)
        })
        .collect();
    let mut order = scored.clone();
    // All zero: the sections from the top.
    order.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let (mut used, mut keep) = (0usize, Vec::new());
    for (i, _) in order {
        let text = sections[i].join("\n");
        let len = text.chars().count() + 1;
        if used + len <= budget {
            used += len;
            keep.push((i, text));
            continue;
        }
        // The last one, cut at a line end (only when more than its heading fits).
        let mut cut = Vec::new();
        for line in &sections[i] {
            if used + line.chars().count() + 1 > budget {
                break;
            }
            used += line.chars().count() + 1;
            cut.push(*line);
        }
        if cut.len() > 1 {
            keep.push((i, cut.join("\n")));
        }
        break;
    }
    keep.sort();
    keep.into_iter().map(|(_, t)| t).collect::<Vec<_>>().join("\n")
}

/// One meeting's block for the cross-meeting prompt:
/// "### [2] Title | Tuesday, 11 November 2026, 09:44 | 31 min | with Sam", the notes (up to 60% of
/// the budget; all of it with `notes_only`), then the transcript stretches that share a word.
pub fn digest(n: usize, m: &crate::store::Meeting, segs: &[Segment], words: &HashSet<String>, intent: Option<crate::search::Intent>, budget: usize, notes_only: bool) -> String {
    let title = [m.title.trim(), m.cal.trim()].into_iter().find(|t| !t.is_empty()).unwrap_or("Notes not written yet");
    let mut head = format!("### [{n}] {title}");
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(&m.ts) {
        head.push_str(&t.format(" | %A, %-d %B %Y, %H:%M").to_string());
    }
    head.push_str(&format!(" | {} min", ((m.secs / 60.0).round() as i64).max(1)));
    let people: Vec<&str> = m.people.split(" | ").map(str::trim).filter(|p| !p.is_empty()).collect();
    if !people.is_empty() {
        head.push_str(&format!(" | with {}", people.join(", ")));
    }
    let notes = pick_notes(&m.notes, words, intent, if notes_only { budget } else { budget * 6 / 10 });
    let mut out = head;
    if !notes.is_empty() {
        out.push('\n');
        out.push_str(&notes);
    }
    if !notes_only {
        let rest = budget.saturating_sub(notes.chars().count());
        let lines: Vec<String> = transcript_text(segs).lines().map(str::to_string).collect();
        // Short stretches: a meeting's share is often under 1,000 characters.
        let picked = pick_windows(&lines, words, rest, 3, false);
        if !picked.is_empty() {
            out.push_str("\nTranscript:\n");
            out.push_str(&picked);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speech-like test signal: noise shaped into syllables (4 Hz on/off), deterministic.
    fn babble(seed: u32, secs: f32) -> Vec<f32> {
        let mut x = seed;
        let n = (secs * audio::RATE as f32) as usize;
        let mut prev = 0.0f32;
        (0..n)
            .map(|i| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let white = (x >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0;
                prev = 0.6 * prev + 0.4 * white; // a little low-pass, like a voice
                let env = ((i as f32 / audio::RATE as f32) * std::f32::consts::TAU * 4.0).sin().max(0.0);
                prev * env * 0.5
            })
            .collect()
    }

    fn energy(s: &[f32]) -> f32 {
        s.iter().map(|v| v * v).sum::<f32>() / s.len().max(1) as f32
    }

    /// The far end plays for 8 s (the mic hears only its echo), then the user talks alone for 3 s.
    /// The echo must drop a lot once AEC3 has converged, and the user's own speech must pass.
    #[test]
    fn aec_removes_echo_and_keeps_the_user() {
        let rate = audio::RATE as usize;
        let lead = rate / 10; // the speaker track opened 100 ms before the mic
        let far: Vec<f32> = [babble(7, 8.0), vec![0.0; rate * 3]].concat();
        let near: Vec<f32> = [vec![0.0; rate * 8], babble(99, 3.0)].concat();
        // Echo: 60 ms later, quieter, a bit smeared (room + speaker).
        let delay = rate * 60 / 1000;
        let mic: Vec<f32> = (0..far.len())
            .map(|i| {
                let e = |k: usize| if i >= delay + k { far[i - delay - k] } else { 0.0 };
                0.45 * e(0) + 0.15 * e(1) + 0.05 * e(2) + near[i]
            })
            .collect();
        let speakers: Vec<f32> = [vec![0.3; lead], far.clone()].concat(); // the lead is dropped

        // Like the meeting worker: about a second of each per tick, not exactly equal.
        let out = run(Aec::new(lead + AEC_LEAD), &speakers, &mic, |_| (rate + 37, rate));
        check(&mic, &near, &out, "balanced ticks");
        // A tick after a long transcription: 4 s of both at once.
        let out = run(Aec::new(lead + AEC_LEAD), &speakers, &mic, |i| if i % 3 == 2 { (rate * 4, rate * 4) } else { (rate, rate) });
        check(&mic, &near, &out, "uneven ticks");
    }

    fn run(mut aec: Aec, speakers: &[f32], mic: &[f32], tick: impl Fn(usize) -> (usize, usize)) -> Vec<f32> {
        let mut out = Vec::new();
        let (mut s, mut m, mut i) = (0, 0, 0);
        while m < mic.len() {
            let (ds, dm) = tick(i);
            let sn = (s + ds).min(speakers.len());
            let mn = (m + dm).min(mic.len());
            out.extend(aec.process(&speakers[s..sn], mic[m..mn].to_vec(), false));
            (s, m, i) = (sn, mn, i + 1);
        }
        out.extend(aec.process(&[], Vec::new(), true));
        assert_eq!(out.len(), mic.len(), "every mic sample comes back");
        out
    }

    fn check(mic: &[f32], near: &[f32], out: &[f32], what: &str) {
        let rate = audio::RATE as usize;

        let (a, b) = (rate * 4, rate * 8); // echo only, after convergence
        let erle = 10.0 * (energy(&mic[a..b]) / energy(&out[a..b]).max(1e-12)).log10();
        let kept = energy(&out[rate * 9..rate * 11]) / energy(&near[rate * 9..rate * 11]);
        eprintln!("{what}: echo reduced by {erle:.1} dB; user speech kept at {:.0}% energy", kept * 100.0);
        assert!(erle > 15.0, "{what}: echo only reduced by {erle:.1} dB");
        assert!(kept > 0.5, "{what}: user speech dropped to {:.0}% energy", kept * 100.0);
    }

    fn meeting(id: i64, notes: &str) -> crate::store::Meeting {
        crate::store::Meeting {
            id,
            ts: "2026-11-11T09:44:02+03:30".into(),
            secs: 1860.0,
            title: "Release plan and budget".into(),
            transcript: String::new(),
            notes: notes.into(),
            my_notes: String::new(),
            chat: String::new(),
            people: "Sam".into(),
            cal: String::new(),
            template: String::new(),
            parts: String::new(),
        }
    }

    fn seg(start: f32, text: &str) -> Segment {
        Segment { who: "Them".into(), start, end: start + 2.0, text: text.into() }
    }

    #[test]
    fn digest_blocks() {
        let words: HashSet<String> = ["budget".to_string()].into();
        let segs: Vec<Segment> = (0..40).map(|i| seg(i as f32 * 3.0, if i == 30 { "the budget is cut by ten percent" } else { "small talk about the weather" })).collect();
        let d = digest(2, &meeting(1, "## Release\n- Thursday"), &segs, &words, None, 3_000, false);
        assert!(d.starts_with("### [2] Release plan and budget | Wednesday, 11 November 2026, 09:44 | 31 min | with Sam\n## Release\n- Thursday\nTranscript:\n"), "{d}");
        assert!(d.contains("the budget is cut"));
        // Only stretches that share a word: the 3 lines around line 30.
        assert_eq!(d.matches("[01:").count() + d.matches("[00:").count(), 3);
        // A share too small for a whole stretch still gets the line that matters.
        let d = digest(1, &meeting(1, ""), &segs, &words, None, 50, false);
        assert!(d.ends_with("Transcript:\n[01:30] Them: the budget is cut by ten percent"), "{d}");
        // Digest mode: notes only.
        assert!(!digest(1, &meeting(1, "## Release\n- Thursday"), &segs, &words, None, 3_000, true).contains("Transcript:"));
        // No shared word: no transcript part.
        assert!(!digest(1, &meeting(1, ""), &segs, &HashSet::new(), None, 3_000, false).contains("Transcript:"));
    }

    #[test]
    fn long_notes_keep_the_sections_that_matter() {
        let notes = format!("## Weather\n- {}\n## Budget\n- cut by ten percent\n## Next steps\n- **Send the deck** (Sam)\n- **Book the room** (Alex)", "sunny ".repeat(40));
        let words: HashSet<String> = ["budget".to_string()].into();
        let got = pick_notes(&notes, &words, Some(crate::search::Intent::NextSteps), 120);
        assert_eq!(got, "## Budget\n- cut by ten percent\n## Next steps\n- **Send the deck** (Sam)\n- **Book the room** (Alex)");
        // Too small for the whole last section: cut at a line end.
        let got = pick_notes(&notes, &words, Some(crate::search::Intent::NextSteps), 60);
        assert_eq!(got, "## Next steps\n- **Send the deck** (Sam)", "{got}");
        // Nothing shared: from the top.
        let got = pick_notes(&notes, &HashSet::new(), None, 300);
        assert!(got.starts_with("## Weather"));
        // The per-meeting Ask matches Persian written with Arabic yeh.
        assert!(word_set("كيفيت بالا").contains("کیفیت"));
    }

    #[test]
    fn echo_backstop_keeps_short_interjections() {
        let them = Segment { who: "Them".into(), start: 10.0, end: 16.0, text: "we should move the release to Thursday then".into() };
        let yes = Segment { who: "You".into(), start: 12.0, end: 13.0, text: "yes exactly".into() };
        let echo = Segment { who: "You".into(), start: 10.5, end: 16.0, text: "move the release to Thursday".into() };
        let all = vec![them, yes.clone(), echo.clone()];
        assert!(!is_echo(&yes, &all));
        assert!(is_echo(&echo, &all));
        assert_eq!(clean_transcript(&all).len(), 2);
    }

    #[test]
    fn transcript_for_llm_coalesces_short_same_speaker_pauses() {
        let segs = vec![
            Segment { who: "Sam".into(), start: 10.0, end: 12.0, text: "Yeah so about the quote".into() },
            Segment { who: "Sam".into(), start: 14.0, end: 17.0, text: "we can do twelve thousand.".into() },
            Segment { who: "You".into(), start: 18.0, end: 20.0, text: "Sounds good.".into() },
            Segment { who: "Sam".into(), start: 30.0, end: 32.0, text: "I'll send it Thursday.".into() },
            Segment { who: "Sam".into(), start: 45.0, end: 47.0, text: "After a long pause.".into() },
        ];
        let got = transcript_for_llm(&segs);
        assert_eq!(
            got,
            "[00:10] Sam: Yeah so about the quote we can do twelve thousand.\n[00:18] You: Sounds good.\n[00:30] Sam: I'll send it Thursday.\n[00:45] Sam: After a long pause."
        );
    }

    #[test]
    fn quietest_cut_finds_silence_valley() {
        let rate = 16_000usize;
        let mut samples = vec![0.4f32; rate * 10];
        // Silent 300 ms valley centered at 7.5 s (inside the last 5 s search window).
        for s in &mut samples[rate * 7 + rate / 3..rate * 7 + rate * 2 / 3] {
            *s = 0.0;
        }
        let cut = quietest_cut(&samples, rate);
        assert!(cut >= rate * 7 + rate / 3 && cut <= rate * 7 + rate * 2 / 3, "cut was {cut}");
    }

    #[test]
    fn main_language_detects_greek_chinese_and_persian() {
        assert_eq!(main_language(&[seg(0.0, "Καλημέρα, αύριο έχουμε συνάντηση για το budget")]), Some("Greek"));
        assert_eq!(main_language(&[seg(0.0, "我们明天上午十点讨论项目进度")]), Some("Chinese"));
        assert_eq!(main_language(&[seg(0.0, "سلام، فردا درباره‌ی بودجه صحبت می‌کنیم")]), Some("Persian"));
        assert_eq!(main_language(&[seg(0.0, "Vamos a revisar el presupuesto mañana")]), None);
    }

    #[test]
    fn word_set_retains_cjk_characters() {
        let ws = word_set("明日の会議予算について");
        assert!(ws.contains("会") && ws.contains("議") && ws.contains("予") && ws.contains("算"), "got {ws:?}");
    }

    #[test]
    fn live_speaker_state_upgrades_1on1_retroactively_and_handles_group_calls() {
        let mut st = LiveSpeakerState::default();
        let mut appt = crate::smart::Appointment::default();
        let mut history = vec![
            Segment { who: "Them".into(), start: 1.0, end: 3.0, text: "Can you hear me?".into() },
            Segment { who: "You".into(), start: 3.5, end: 5.0, text: "Yes loud and clear.".into() },
        ];
        // Remote speaker introduces themselves -> retroactively relabels earlier "Them" bubble too!
        let mut s3 = Segment { who: "Them".into(), start: 6.0, end: 8.5, text: "Great, this is Nikos calling about the quote.".into() };
        let ev = st.apply_segment(&mut s3, &mut history, &mut appt, "Moe", false).expect("should emit event");
        assert_eq!(s3.who, "Nikos");
        assert_eq!(history[0].who, "Nikos");
        assert_eq!(history[1].who, "You");
        assert_eq!(ev.retroactive_who.as_deref(), Some("Nikos"));
        assert_eq!(appt.people, vec!["Nikos".to_string()]);
        history.push(s3);

        // Second remote speaker introduces themselves -> transitions cleanly to multi-speaker without wiping Nikos
        let mut s4 = Segment { who: "Them".into(), start: 12.0, end: 14.0, text: "Hi, my name is Maria, I just joined.".into() };
        let ev2 = st.apply_segment(&mut s4, &mut history, &mut appt, "Moe", false).expect("should add Maria");
        assert_eq!(s4.who, "Maria");
        assert_eq!(history[0].who, "Nikos");
        assert_eq!(ev2.retroactive_who, None);
        assert_eq!(appt.people, vec!["Nikos".to_string(), "Maria".to_string()]);
        history.push(s4);

        // "You" directly address Nikos -> immediate remote reply within 6 s is attributed to Nikos
        let mut s5 = Segment { who: "You".into(), start: 20.0, end: 22.0, text: "Nikos, is the invoice ready?".into() };
        assert!(st.apply_segment(&mut s5, &mut history, &mut appt, "Moe", false).is_none());
        assert_eq!(s5.who, "You");
        history.push(s5);

        let mut s6 = Segment { who: "Them".into(), start: 23.0, end: 25.0, text: "Yes, sending it today.".into() };
        assert!(st.apply_segment(&mut s6, &mut history, &mut appt, "Moe", false).is_none());
        assert_eq!(s6.who, "Nikos");
        history.push(s6);

        // After a long gap (> 12 s) with no cue on a group call -> ambiguous stays "Them"
        let mut s7 = Segment { who: "Them".into(), start: 50.0, end: 52.0, text: "Sounds good to me.".into() };
        assert!(st.apply_segment(&mut s7, &mut history, &mut appt, "Moe", false).is_none());
        assert_eq!(s7.who, "Them");
    }

    #[test]
    fn participant_roster_never_labels_client_as_user_and_scrubs_leaked_aliases() {
        // Real bug scenario: user_name is blank or formal, user says "Hello, Moe speaking",
        // client says garbled "I'm a kid, man", and old saved metadata accidentally put "Moe" in others.
        let segs = vec![
            Segment { who: "You".into(), start: 1.0, end: 3.0, text: "Hello, Moe speaking from support.".into() },
            Segment { who: "Moe".into(), start: 4.0, end: 6.0, text: "I'm a kid, man. My login keeps signing me out.".into() },
            Segment { who: "You".into(), start: 7.0, end: 9.0, text: "Let me remote in and fix that.".into() },
        ];
        let roster = analyze_participants(&segs, "Moe Mobasheri", &["Moe".into()]);
        assert_eq!(roster.me_display, "Moe Mobasheri");
        assert!(roster.others.is_empty(), "user alias must never stay in others: {:?}", roster.others);
        let formatted = transcript_for_llm_named(&segs, &roster);
        assert!(formatted.contains("[00:01] Moe Mobasheri (Me): Hello, Moe speaking"), "{formatted}");
        assert!(formatted.contains("[00:04] Other speaker: I'm a kid, man."), "{formatted}");
        let header = with_participants(&formatted, "", &roster);
        assert!(header.contains("NEVER assign this name to the client or other speaker"));
        assert!(header.contains("real name NOT confirmed"));
    }

    #[test]
    fn meeting_language_lock_and_ellipsis_scrub_work_on_bilingual_calls() {
        let segs = vec![
            Segment { who: "You".into(), start: 1.0, end: 3.0, text: "... ...".into() },
            Segment { who: "You".into(), start: 4.0, end: 8.0, text: "... سلام، امروز درباره‌ی سیستم انونتوری و پیمنت Square صحبت می‌کنیم ...".into() },
            Segment { who: "Them".into(), start: 9.0, end: 13.0, text: "... برای بوتاکس هر سه تا چهار ماه ریمایندر بذاریم و اسکالپچر سالانه ...".into() },
            Segment { who: "You".into(), start: 14.0, end: 18.0, text: "بله، با اکانت Office 365 لاگین می‌کنن که اگه کسی رفت دسترسیش بسته بشه.".into() },
            Segment { who: "Them".into(), start: 19.0, end: 23.0, text: "خیلی خوبه، فردا فایل اکسل رو از آفیس می‌فرستم و بادی کانتورینگ هم اضافه می‌کنیم.".into() },
        ];
        assert_eq!(detect_meeting_language_lock(&segs), Some("fa"));
        let roster = analyze_participants(&segs, "Moe", &[]);
        let formatted = transcript_for_llm_named(&segs, &roster);
        assert!(!formatted.contains("..."), "ellipses must be scrubbed before LLM: {formatted}");
        assert_eq!(formatted.lines().count(), 4, "punctuation-only segment must be dropped: {formatted}");
    }
}
