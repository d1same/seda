//! Export a call/meeting as clean Markdown for copying or sharing on Android.
use crate::store::Meeting;

pub struct What {
    pub notes: bool,
    pub mine: bool,
    pub transcript: bool,
}

impl What {
    pub const ALL: What = What { notes: true, mine: true, transcript: true };
}

fn name_of(m: &Meeting) -> String {
    [m.title.trim(), m.cal.trim()].into_iter().find(|t| !t.is_empty()).unwrap_or("Call").to_string()
}

fn people_of(m: &Meeting) -> Vec<&str> {
    m.people.split(" | ").map(str::trim).filter(|p| !p.is_empty()).collect()
}

fn minutes(m: &Meeting) -> i64 {
    if m.secs <= 0.0 { 0 } else { ((m.secs / 60.0).round() as i64).max(1) }
}

fn demote(md: &str) -> String {
    md.trim()
        .lines()
        .map(|l| {
            let hashes = l.chars().take_while(|c| *c == '#').count();
            if hashes > 0 && l[hashes..].starts_with(' ') { format!("{}{}", "#".repeat((hashes + 2).min(6)), &l[hashes..]) } else { l.to_string() }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn markdown(m: &Meeting, me: &str, what: &What) -> String {
    let title = name_of(m);
    let ts = chrono::DateTime::parse_from_rfc3339(&m.ts).ok();
    let people = people_of(m);
    let mut out = format!("# {title}\n\n");
    let mut meta: Vec<String> = Vec::new();
    if let Some(t) = ts {
        meta.push(t.format("%A, %-d %B %Y").to_string());
        meta.push(t.format("%H:%M").to_string());
    }
    meta.push(format!("{} min", minutes(m)));
    if !people.is_empty() {
        meta.push(format!("with {}", people.join(", ")));
    }
    out.push_str(&format!("{}\n\n", meta.join(" · ")));
    if what.notes && !m.notes.trim().is_empty() {
        out.push_str(&format!("{}\n\n", m.notes.trim()));
    }
    if what.mine && !m.my_notes.trim().is_empty() {
        out.push_str(&format!("## My notes\n\n{}\n\n", demote(&m.my_notes)));
    }
    let segs: Vec<crate::meeting::Segment> = serde_json::from_str(&m.transcript).unwrap_or_default();
    if what.transcript && !segs.is_empty() {
        let me = me.trim();
        let lines: Vec<String> = segs
            .iter()
            .map(|s| {
                let who = if s.who == "You" && !me.is_empty() { me } else { s.who.as_str() };
                format!("[{:02}:{:02}] **{who}:** {}", s.start as u32 / 60, s.start as u32 % 60, s.text.trim())
            })
            .collect();
        out.push_str(&format!("## Transcript\n\n{}\n\n", lines.join("\n\n")));
    }
    format!("{}\n", out.trim_end())
}
