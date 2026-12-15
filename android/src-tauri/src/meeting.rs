//! Call & meeting transcript formatting, chunking, structured note orchestration, and Ask retrieval.
use crate::{Core, log};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Serialize, Deserialize, Clone)]
pub struct Segment {
    /// "Call", "You", "Them", or a person's name.
    pub who: String,
    /// Seconds from the start of the recording.
    pub start: f32,
    #[serde(default)]
    pub end: f32,
    pub text: String,
}

pub const WINDOW_SECS: f32 = 600.0;
// Sized to fit Android's 8,192-token llama-server context window alongside system prompts,
// user notes, and 1,200-token output budget without hitting context overflow.
const SINGLE_PASS_CHARS: usize = 12_000;
const SINGLE_PASS_CHARS_DENSE: usize = 6_500;

/// Split at the quietest 100 ms valley in the last 5 s so we never cut a word in half.
pub fn quietest_cut(samples: &[f32], rate: usize) -> usize {
    let win = (rate / 10).max(1);
    let search_from = samples.len().saturating_sub(rate * 5);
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

fn window(segs: &[Segment], from: f32, to: f32) -> Vec<Segment> {
    let mut w: Vec<Segment> = segs.iter().filter(|s| s.start >= from && s.start < to).cloned().collect();
    w.sort_by(|a, b| a.start.total_cmp(&b.start));
    w
}

fn with_context(transcript: &str, subject: &str, others: &[String]) -> String {
    let mut header = String::new();
    let subject: String = crate::llm::escape_prompt_delimiters(subject)
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    let subject = subject.trim();
    if !subject.is_empty() {
        header.push_str(&format!("Call / recording title: {subject}\n"));
    }
    let people = crate::smart::people_header(others);
    if !people.is_empty() {
        header.push_str(&people);
    } else if !header.is_empty() {
        header.push('\n');
    }
    if header.is_empty() { transcript.to_string() } else { format!("{header}{transcript}") }
}

pub fn write_notes(
    core: &std::sync::Arc<Core>,
    segs: &[Segment],
    saved_parts: Option<(Vec<String>, f32)>,
    my_notes: &str,
    subject: &str,
    others: &[String],
    template: &crate::templates::Template,
) -> anyhow::Result<(String, Vec<String>, f32)> {
    const MAX_MEETING_SECS: f32 = 86_400.0;
    const MAX_WINDOWS: usize = 144;
    let (mut parts, from) = saved_parts.unwrap_or_else(|| (Vec::new(), 0.0));
    let from = if from.is_finite() { from.clamp(0.0, MAX_MEETING_SECS) } else { 0.0 };
    let user = core.settings.read().user_name.clone();
    let vocab = core.vocab();
    let language = main_language(segs);
    let end = segs
        .iter()
        .map(|s| s.end.max(s.start))
        .filter(|t| t.is_finite())
        .fold(0.0f32, f32::max)
        .clamp(0.0, MAX_MEETING_SECS);
    let minutes = (end / 60.0).round() as u32;
    let full = with_context(&transcript_for_llm(segs), subject, others);
    let single = if is_dense_script_str(&full) { SINGLE_PASS_CHARS_DENSE } else { SINGLE_PASS_CHARS };
    core.with_llm(true, |llm| {
        if full.chars().count() <= single {
            return Ok((llm.meeting_single(&full, language, my_notes, &user, &vocab, minutes, template)?, Vec::new(), 0.0));
        }
        let mut a = from;
        let mut windows = 0usize;
        while a <= end && windows < MAX_WINDOWS {
            windows += 1;
            let chunk = window(segs, a, a + WINDOW_SECS);
            if !chunk.is_empty() {
                log::log(format!("meeting notes: part {}", parts.len() + 1));
                parts.push(llm.meeting_part(&with_context(&transcript_for_llm(&chunk), subject, others), language, &user, &vocab)?);
            }
            a += WINDOW_SECS;
        }
        log::log(format!("meeting notes: merging {} parts", parts.len()));
        let notes = llm.meeting_merge(&parts, language, my_notes, &user, &vocab, minutes, template)?;
        Ok((notes, parts, end))
    })
}

pub fn transcript_text(segs: &[Segment]) -> String {
    segs.iter()
        .map(|s| format!("[{:02}:{:02}] {}: {}", s.start as u32 / 60, s.start as u32 % 60, s.who, s.text))
        .collect::<Vec<_>>()
        .join("\n")
}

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

fn is_dense_script_char(c: char) -> bool {
    matches!(
        c,
        '\u{0370}'..='\u{03FF}'
            | '\u{1F00}'..='\u{1FFF}'
            | '\u{0400}'..='\u{04FF}'
            | '\u{0590}'..='\u{06FF}'
            | '\u{0900}'..='\u{0D7F}'
            | '\u{0E00}'..='\u{0E7F}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{3400}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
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

pub fn main_language(segs: &[Segment]) -> Option<&'static str> {
    let (mut arabic_script, mut persian_clues, mut arabic_clues) = (0usize, 0usize, 0usize);
    let (mut greek, mut cjk, mut kana, mut hangul, mut cyrillic, mut devanagari, mut hebrew, mut latin) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    for c in segs.iter().flat_map(|s| s.text.chars()) {
        match c {
            '\u{067E}' | '\u{0686}' | '\u{0698}' | '\u{06AF}' | '\u{06A9}' | '\u{06CC}' => {
                arabic_script += 1;
                persian_clues += 1;
            }
            '\u{0643}' | '\u{064A}' | '\u{0629}' | '\u{0649}' => {
                arabic_script += 1;
                arabic_clues += 1;
            }
            '\u{0600}'..='\u{06FF}' => arabic_script += 1,
            '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}' => greek += 1,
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
    let non_latin_max = [arabic_script, greek, kana + cjk, hangul, cyrillic, devanagari, hebrew].into_iter().max().unwrap_or(0);
    if non_latin_max <= latin || non_latin_max == 0 {
        return None;
    }
    if arabic_script == non_latin_max {
        if arabic_clues > persian_clues * 2 {
            return Some("Arabic");
        }
        return Some("Persian");
    }
    if greek == non_latin_max {
        return Some("Greek");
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

pub fn word_set(t: &str) -> HashSet<String> {
    crate::search::fold(t)
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
        .filter(|w| w.chars().count() > 2 || w.chars().any(is_cjk_char))
        .collect()
}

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

pub fn ask_context(title: &str, notes: &str, segs: &[Segment], question: &str) -> String {
    let budget: usize = if is_dense_script_segs(segs) { 3_800 } else { 5_500 };
    let lines: Vec<String> = transcript_for_llm(segs).lines().map(str::to_string).collect();
    let total: usize = lines.iter().map(|l| l.chars().count() + 1).sum();
    let picked = if total <= budget { lines.join("\n") } else { pick_windows(&lines, &word_set(question), budget, 12, true) };
    let raw = format!("# Meeting notes: {title}\n{notes}\n\n# Transcript\n{picked}");
    crate::llm::escape_prompt_delimiters(&raw)
}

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
    let mut order: Vec<(usize, usize)> = sections
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let heading = s.first().and_then(|l| l.strip_prefix("## ")).unwrap_or("");
            let bonus = if wanted.is_some() && crate::templates::kind_of(heading) == wanted { 3 } else { 0 };
            (i, words.intersection(&word_set(&s.join(" "))).count() + bonus)
        })
        .collect();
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
        let picked = pick_windows(&lines, words, rest, 3, false);
        if !picked.is_empty() {
            out.push_str("\nTranscript:\n");
            out.push_str(&picked);
        }
    }
    out
}
