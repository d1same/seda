//! SQLite storage: dictation history, meetings, personal vocabulary, learned fixes.
//! Corrected history entries that still have their audio double as voice-training data.
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params, Connection};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct Store {
    conn: Mutex<Connection>,
    /// The search index failed once: said in the log, then quiet (search just finds nothing).
    fts_warned: AtomicBool,
}

#[derive(Serialize, Clone)]
pub struct HistoryItem {
    pub id: i64,
    pub ts: String,
    pub app: String,
    pub style: String,
    pub raw: String,
    pub cleaned: String,
    pub corrected: Option<String>,
    pub audio: Option<String>,
    pub secs: f64,
    pub asr_ms: i64,
    pub llm_ms: i64,
}

/// A meeting: the transcript is JSON (a list of segments), the notes are Markdown written by the AI.
#[derive(Serialize)]
pub struct Meeting {
    pub id: i64,
    pub ts: String,
    pub secs: f64,
    pub title: String,
    pub transcript: String,
    pub notes: String,
    /// What the user typed during the meeting.
    pub my_notes: String,
    /// JSON list of {role: "you"|"ai", text} — the Ask conversation.
    pub chat: String,
    /// Other people from the Outlook appointment, joined with " | ".
    #[serde(default)]
    pub people: String,
    /// Calendar subject, kept so a search still finds it after the notes rename the meeting.
    #[serde(default)]
    pub cal: String,
    /// The note template chosen for this meeting ('' = never chosen, behaves as Auto).
    #[serde(default)]
    pub template: String,
    /// JSON: {"parts": [...], "until": secs}. The part notes behind the final notes, kept so a
    /// resumed meeting only needs notes for its new stretch.
    #[serde(skip)]
    pub parts: String,
}

#[derive(Serialize)]
pub struct Fix {
    pub wrong: String,
    pub right: String,
    pub hits: i64,
}

#[derive(Serialize)]
pub struct TrainingStats {
    pub samples: i64,
    pub seconds: f64,
    pub total_dictations: i64,
}

#[derive(Clone, Debug)]
pub struct SyncMeetingRow {
    pub id: i64,
    pub sync_id: String,
    pub ts: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub secs: f64,
    pub title: String,
    pub transcript: String,
    pub notes: String,
    pub my_notes: String,
    pub chat: String,
    pub people: String,
    pub cal: String,
    pub template: String,
}

#[derive(Clone, Debug)]
pub struct SyncVocabRow {
    pub term: String,
    pub updated_at: i64,
}

#[derive(Clone, Debug)]
pub struct SyncFixRow {
    pub wrong: String,
    pub right: String,
    pub hits: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug)]
pub struct SyncStateRow {
    pub remote_etag: String,
    pub synced_at: i64,
    pub content_hash: String,
}

pub fn now_utc_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn parse_ts_ms(ts: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(ts)
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|_| now_utc_ms())
}

pub fn new_uuid_v4() -> String {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        let fallback = (now_utc_ms() as u128) ^ ((std::process::id() as u128) << 64);
        b = fallback.to_le_bytes();
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

impl Store {
    pub fn open() -> anyhow::Result<Self> {
        Self::from_connection(Connection::open(crate::settings::data_dir().join("seda.db"))?)
    }

    /// Migrates the database to the current schema. Every step is idempotent, so a 0.3.0 database
    /// opens too; a failure to create the search index is logged and never fails the open.
    pub fn from_connection(conn: Connection) -> anyhow::Result<Self> {
        // WAL lets meeting checkpoints, dictations, and UI reads run concurrently without stalling.
        let _ = conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");
        // Deleted dictations and meetings are overwritten in the file, not just unlinked.
        conn.execute_batch("PRAGMA secure_delete = ON;")?;
        // A meeting checkpoint and a dictation may write at the same moment: wait, don't drop one.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS history(
                id INTEGER PRIMARY KEY, ts TEXT NOT NULL, app TEXT, style TEXT, raw TEXT, cleaned TEXT,
                corrected TEXT, audio TEXT, secs REAL, asr_ms INTEGER, llm_ms INTEGER);
             CREATE TABLE IF NOT EXISTS vocab(term TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS fixes(wrong TEXT PRIMARY KEY, right TEXT NOT NULL, hits INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS meetings(
                id INTEGER PRIMARY KEY, ts TEXT NOT NULL, secs REAL, title TEXT, transcript TEXT, notes TEXT);",
        )?;
        // Added after the first meetings release: older databases get the columns here.
        for col in ["my_notes", "chat", "parts", "people", "cal", "template"] {
            let _ = conn.execute(&format!("ALTER TABLE meetings ADD COLUMN {col} TEXT DEFAULT ''"), []);
        }
        // While the meeting is recording: the time (Unix seconds) of its last checkpoint; 0 when
        // finished. A row whose checkpoints stopped more than a minute ago was left behind by a crash.
        let _ = conn.execute("ALTER TABLE meetings ADD COLUMN live INTEGER DEFAULT 0", []);
        // Cross-device sync metadata (idempotent upgrades for existing databases).
        let _ = conn.execute("ALTER TABLE meetings ADD COLUMN sync_id TEXT DEFAULT ''", []);
        let _ = conn.execute("ALTER TABLE meetings ADD COLUMN created_at INTEGER DEFAULT 0", []);
        let _ = conn.execute("ALTER TABLE meetings ADD COLUMN updated_at INTEGER DEFAULT 0", []);
        let _ = conn.execute("CREATE UNIQUE INDEX IF NOT EXISTS idx_meetings_sync_id ON meetings(sync_id) WHERE sync_id <> ''", []);
        let _ = conn.execute("ALTER TABLE vocab ADD COLUMN updated_at INTEGER DEFAULT 0", []);
        let _ = conn.execute("ALTER TABLE fixes ADD COLUMN updated_at INTEGER DEFAULT 0", []);
        let _ = conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sync_tombstones(
                kind TEXT NOT NULL, key TEXT NOT NULL, deleted_at INTEGER NOT NULL,
                PRIMARY KEY(kind, key));
             CREATE TABLE IF NOT EXISTS sync_state(
                kind TEXT NOT NULL, key TEXT NOT NULL, remote_etag TEXT NOT NULL,
                synced_at INTEGER NOT NULL, content_hash TEXT NOT NULL,
                PRIMARY KEY(kind, key));",
        );
        // Backfill missing sync_id / created_at / updated_at on legacy rows.
        {
            let mut missing = Vec::new();
            if let Ok(mut st) = conn.prepare(
                "SELECT id, ts, COALESCE(sync_id,''), COALESCE(created_at,0), COALESCE(updated_at,0)
                 FROM meetings WHERE COALESCE(sync_id,'')='' OR COALESCE(created_at,0)=0 OR COALESCE(updated_at,0)=0",
            ) {
                if let Ok(rows) = st.query_map([], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?))
                }) {
                    missing.extend(rows.filter_map(Result::ok));
                }
            }
            for (id, ts, sid, ca, ua) in missing {
                let sync_id = if sid.is_empty() { new_uuid_v4() } else { sid };
                let created_at = if ca == 0 { parse_ts_ms(&ts) } else { ca };
                let updated_at = if ua == 0 { created_at } else { ua };
                let _ = conn.execute(
                    "UPDATE meetings SET sync_id=?1, created_at=?2, updated_at=?3 WHERE id=?4",
                    params![sync_id, created_at, updated_at, id],
                );
            }
            let now = now_utc_ms();
            let _ = conn.execute("UPDATE vocab SET updated_at=?1 WHERE COALESCE(updated_at,0)=0", [now]);
            let _ = conn.execute("UPDATE fixes SET updated_at=?1 WHERE COALESCE(updated_at,0)=0", [now]);
        }
        // Full-text search over meetings: one row per meeting (rowid = meetings.id). Contentless:
        // the indexed text is the folded form (search::fold), and snippets come from the original.
        if let Err(e) = conn.execute_batch(
            "CREATE VIRTUAL TABLE IF NOT EXISTS meeting_fts USING fts5(
                title, people, notes, said, joined,
                content='', contentless_delete=1,
                tokenize=\"unicode61 remove_diacritics 2\");",
        ) {
            crate::log::log(format!("search index unavailable: {e}"));
        }
        if let Err(e) = conn.execute_batch("CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY, v TEXT NOT NULL);") {
            crate::log::log(format!("kv table unavailable: {e}"));
        }
        Ok(Self { conn: Mutex::new(conn), fts_warned: AtomicBool::new(false) })
    }

    /// A failed index write is said once in the log and swallowed: it must never fail a save.
    fn fts_failed(&self, what: &str, e: impl std::fmt::Display) {
        if !self.fts_warned.swap(true, Ordering::SeqCst) {
            crate::log::log(format!("search index: {what} failed ({e})"));
        }
    }

    /// Index one meeting again, in its own transaction. Called with the connection lock held.
    fn reindex(&self, c: &Connection, id: i64) {
        let r = c.unchecked_transaction().and_then(|tx| {
            index_row(&tx, id)?;
            tx.commit()
        });
        if let Err(e) = r {
            self.fts_failed("update", e);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_history(&self, app: &str, style: &str, raw: &str, cleaned: &str, audio: Option<&str>, secs: f64, asr_ms: i64, llm_ms: i64) -> i64 {
        let c = self.conn.lock();
        let _ = c.execute(
            "INSERT INTO history(ts,app,style,raw,cleaned,audio,secs,asr_ms,llm_ms) VALUES(?,?,?,?,?,?,?,?,?)",
            params![chrono::Local::now().to_rfc3339(), app, style, raw, cleaned, audio, secs, asr_ms, llm_ms],
        );
        c.last_insert_rowid()
    }

    pub fn history(&self, limit: i64) -> Vec<HistoryItem> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare(
            "SELECT id,ts,app,style,raw,cleaned,corrected,audio,secs,asr_ms,llm_ms FROM history ORDER BY id DESC LIMIT ?",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([limit], |r| {
            Ok(HistoryItem {
                id: r.get(0)?, ts: r.get(1)?, app: r.get(2)?, style: r.get(3)?, raw: r.get(4)?, cleaned: r.get(5)?,
                corrected: r.get(6)?, audio: r.get(7)?, secs: r.get(8)?, asr_ms: r.get(9)?, llm_ms: r.get(10)?,
            })
        }) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    pub fn delete_history(&self, id: i64) {
        let c = self.conn.lock();
        if let Ok(Some(path)) = c.query_row("SELECT audio FROM history WHERE id=?", [id], |r| r.get::<_, Option<String>>(0)) {
            let _ = std::fs::remove_file(path);
        }
        let _ = c.execute("DELETE FROM history WHERE id=?", [id]);
        // Truncate the WAL immediately so deleted dictation text does not linger on disk.
        let _ = c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }

    /// Save the user's corrected text and learn safe word-level mishearings from it.
    pub fn correct(&self, id: i64, text: &str) -> Vec<(String, String)> {
        let before: String = {
            let c = self.conn.lock();
            let b: String = c.query_row("SELECT COALESCE(corrected, cleaned) FROM history WHERE id=?", [id], |r| r.get(0)).unwrap_or_default();
            let _ = c.execute("UPDATE history SET corrected=? WHERE id=?", params![text, id]);
            b
        };
        // Run LCS outside the SQLite lock so live checkpoints and UI queries never stall.
        let learned = diff_substitutions(&before, text);
        if !learned.is_empty() {
            let c = self.conn.lock();
            let now = now_utc_ms();
            for (w, r) in &learned {
                let _ = c.execute(
                    "INSERT INTO fixes(wrong,right,hits,updated_at) VALUES(?,?,0,?) ON CONFLICT(wrong) DO UPDATE SET right=excluded.right, updated_at=excluded.updated_at",
                    params![w, r, now],
                );
                let _ = c.execute("DELETE FROM sync_tombstones WHERE kind='fix' AND key=?", [w]);
            }
        }
        learned
    }

    /// Learn high-confidence proper-noun, acronym, or cross-script spelling fixes when a user edits
    /// meeting notes. Capped and strict so ordinary note rewriting never creates unwanted rules.
    pub fn learn_from_meeting_edit(&self, before: &str, after: &str) -> Vec<(String, String)> {
        if before.trim().is_empty() || after.trim().is_empty() || before == after {
            return Vec::new();
        }
        // Checkbox toggles (`- [ ]` <-> `- [x]`) never represent spelling corrections.
        let strip_boxes = |s: &str| s.replace("[x]", "[ ]").replace("[X]", "[ ]");
        if strip_boxes(before) == strip_boxes(after) {
            return Vec::new();
        }
        let mut learned: Vec<(String, String)> = diff_substitutions(before, after)
            .into_iter()
            .filter(|(w, r)| {
                w.split_whitespace().count() <= 2
                    && r.split_whitespace().count() <= 2
                    && (looks_like_name_or_term(r) || is_cross_script(w, r))
            })
            .take(5)
            .collect();
        learned.sort();
        learned.dedup();
        if learned.is_empty() {
            return learned;
        }
        let c = self.conn.lock();
        let now = now_utc_ms();
        for (w, r) in &learned {
            let _ = c.execute(
                "INSERT INTO fixes(wrong,right,hits,updated_at) VALUES(?,?,0,?) ON CONFLICT(wrong) DO UPDATE SET right=excluded.right, updated_at=excluded.updated_at",
                params![w, r, now],
            );
            let _ = c.execute("DELETE FROM sync_tombstones WHERE kind='fix' AND key=?", [w]);
        }
        learned
    }

    /// A meeting that just started (live until `set_meeting_live(id, false)`).
    pub fn try_begin_meeting(&self, ts: &str) -> rusqlite::Result<i64> {
        let c = self.conn.lock();
        let sid = new_uuid_v4();
        let created = parse_ts_ms(ts);
        let now = now_utc_ms();
        c.execute(
            "INSERT INTO meetings(ts,secs,title,transcript,notes,my_notes,chat,live,sync_id,created_at,updated_at) VALUES(?,0,'','[]','','','[]',strftime('%s','now'),?,?,?)",
            params![ts, sid, created, now],
        )?;
        Ok(c.last_insert_rowid())
    }

    /// Convenience wrapper for tests; production callers use `try_begin_meeting`.
    #[allow(dead_code)]
    pub fn begin_meeting(&self, ts: &str) -> i64 {
        match self.try_begin_meeting(ts) {
            Ok(id) => id,
            Err(e) => {
                crate::log::log(format!("begin_meeting failed: {e}"));
                0
            }
        }
    }

    /// Atomically replace meeting `id` with split conversation 0 and insert conversations 1..N.
    /// Keeps `title` empty until notes generate so crash recovery picks up every split child.
    pub fn split_meeting_atomic(
        &self,
        id: i64,
        ts: &str,
        my_notes: &str,
        template: &str,
        groups: &[(String, f64, String)],
    ) -> rusqlite::Result<Vec<i64>> {
        let c = self.conn.lock();
        let tx = c.unchecked_transaction()?;
        let mut ids = Vec::with_capacity(groups.len());
        let created = parse_ts_ms(ts);
        let now = now_utc_ms();
        for (idx, (hint_title, secs, transcript)) in groups.iter().enumerate() {
            let target_id = if idx == 0 {
                tx.execute(
                    "UPDATE meetings SET secs=?, transcript=?, my_notes=?, parts='', title='', notes='', updated_at=? WHERE id=?",
                    params![secs, transcript, my_notes, now, id],
                )?;
                id
            } else {
                let sid = new_uuid_v4();
                tx.execute(
                    "INSERT INTO meetings(ts,secs,title,transcript,notes,my_notes,chat,cal,template,live,sync_id,created_at,updated_at) VALUES(?,?,'',?,'','','[]',?,?,0,?,?,?)",
                    params![ts, secs, transcript, hint_title, template, sid, created, now],
                )?;
                tx.last_insert_rowid()
            };
            index_row(&tx, target_id)?;
            ids.push(target_id);
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Number of OTHER meetings sharing the exact timestamp `ts` (e.g. siblings from a split call).
    pub fn sibling_count_for_ts(&self, ts: &str, exclude_id: i64) -> i64 {
        self.conn
            .lock()
            .query_row("SELECT COUNT(*) FROM meetings WHERE ts=?1 AND id<>?2", params![ts, exclude_id], |r| r.get(0))
            .unwrap_or(0)
    }

    /// A resumed meeting records again.
    pub fn set_meeting_live(&self, id: i64, live: bool) {
        if live {
            let _ = self.conn.lock().execute("UPDATE meetings SET live=strftime('%s','now') WHERE id=?", [id]);
        } else {
            let _ = self.conn.lock().execute("UPDATE meetings SET live=0, updated_at=?1 WHERE id=?2", params![now_utc_ms(), id]);
        }
    }

    /// Written every few seconds while recording, so a crash loses at most that much.
    pub fn checkpoint_meeting(&self, id: i64, secs: f64, transcript: &str, my_notes: &str, parts: &str) {
        let _ = self
            .conn
            .lock()
            .execute("UPDATE meetings SET secs=?, transcript=?, my_notes=?, parts=?, live=strftime('%s','now') WHERE id=?", params![secs, transcript, my_notes, parts, id]);
    }

    /// Lightweight heartbeat when nothing new was transcribed since the previous checkpoint.
    pub fn touch_meeting_live(&self, id: i64, secs: f64) {
        let _ = self
            .conn
            .lock()
            .execute("UPDATE meetings SET secs=?, live=strftime('%s','now') WHERE id=?", params![secs, id]);
    }

    /// Meetings still marked as recording, with the seconds since their last checkpoint.
    pub fn live_meetings(&self) -> Vec<(i64, i64)> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare("SELECT id, strftime('%s','now') - live FROM meetings WHERE live > 0") else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    /// Meetings whose recording finished (live = 0) but whose note-writing was interrupted before saving.
    pub fn unfinished_meetings(&self) -> Vec<i64> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare(
            "SELECT id FROM meetings WHERE COALESCE(live, 0) = 0 AND trim(COALESCE(title, '')) = '' AND trim(COALESCE(notes, '')) = '' ORDER BY id DESC",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| r.get(0)) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    pub fn update_my_notes(&self, id: i64, my_notes: &str) {
        let c = self.conn.lock();
        let _ = c.execute("UPDATE meetings SET my_notes=?, updated_at=? WHERE id=?", params![my_notes, now_utc_ms(), id]);
        self.reindex(&c, id);
    }

    /// At Stop (also after resuming): the combined transcript, new length and notepad.
    pub fn update_meeting_recording(&self, id: i64, secs: f64, transcript: &str, my_notes: &str) {
        let c = self.conn.lock();
        let _ = c.execute(
            "UPDATE meetings SET secs=?, transcript=?, my_notes=?, updated_at=? WHERE id=?",
            params![secs, transcript, my_notes, now_utc_ms(), id],
        );
        self.reindex(&c, id);
    }

    pub fn set_meeting_parts(&self, id: i64, parts: &str) {
        let _ = self.conn.lock().execute("UPDATE meetings SET parts=? WHERE id=?", params![parts, id]);
    }

    pub fn set_meeting_notes(&self, id: i64, title: &str, notes: &str) {
        let c = self.conn.lock();
        let _ = c.execute("UPDATE meetings SET title=?, notes=?, updated_at=? WHERE id=?", params![title, notes, now_utc_ms(), id]);
        self.reindex(&c, id);
    }

    pub fn set_meeting_meta(&self, id: i64, people: &str, cal: &str) {
        let c = self.conn.lock();
        let _ = c.execute("UPDATE meetings SET people=?, cal=?, updated_at=? WHERE id=?", params![people, cal, now_utc_ms(), id]);
        self.reindex(&c, id);
    }

    pub fn set_meeting_template(&self, id: i64, template: &str) {
        let _ = self.conn.lock().execute("UPDATE meetings SET template=?, updated_at=? WHERE id=?", params![template, now_utc_ms(), id]);
    }

    pub fn meeting_template(&self, id: i64) -> String {
        self.conn.lock().query_row("SELECT COALESCE(template,'') FROM meetings WHERE id=?", [id], |r| r.get(0)).unwrap_or_default()
    }

    /// The template of the latest other meeting with this calendar subject that chose one.
    pub fn template_for_subject(&self, cal: &str, not_id: i64) -> Option<String> {
        if cal.trim().is_empty() {
            return None;
        }
        self.conn
            .lock()
            .query_row(
                "SELECT template FROM meetings WHERE cal=?1 AND id<>?2 AND COALESCE(template,'')<>'' ORDER BY id DESC LIMIT 1",
                params![cal, not_id],
                |r| r.get(0),
            )
            .ok()
    }

    /// True while the row is marked as recording (here or in a copy of Seda that crashed).
    pub fn is_live(&self, id: i64) -> bool {
        self.conn.lock().query_row("SELECT COALESCE(live,0) FROM meetings WHERE id=?", [id], |r| r.get::<_, i64>(0)).is_ok_and(|l| l > 0)
    }

    /// Newest first (by UTC creation time so synced older meetings never jump above newer ones).
    pub fn meetings(&self) -> Vec<Meeting> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare(
            "SELECT id,ts,secs,title,COALESCE(people,''),COALESCE(cal,''),COALESCE(template,'') FROM meetings WHERE COALESCE(live,0)=0 ORDER BY created_at DESC, id DESC",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| {
            Ok(Meeting {
                id: r.get(0)?, ts: r.get(1)?, secs: r.get(2)?, title: r.get(3)?, transcript: String::new(), notes: String::new(),
                my_notes: String::new(), chat: String::new(), parts: String::new(), people: r.get(4)?, cal: r.get(5)?, template: r.get(6)?,
            })
        }) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    pub fn meeting(&self, id: i64) -> Option<Meeting> {
        self.conn
            .lock()
            .query_row("SELECT id,ts,secs,title,transcript,notes,COALESCE(my_notes,''),COALESCE(chat,'[]'),COALESCE(parts,''),COALESCE(people,''),COALESCE(cal,''),COALESCE(template,'') FROM meetings WHERE id=?", [id], |r| {
                Ok(Meeting {
                    id: r.get(0)?, ts: r.get(1)?, secs: r.get(2)?, title: r.get(3)?, transcript: r.get(4)?, notes: r.get(5)?,
                    my_notes: r.get(6)?, chat: r.get(7)?, parts: r.get(8)?, people: r.get(9)?, cal: r.get(10)?, template: r.get(11)?,
                })
            })
            .ok()
    }

    pub fn set_meeting_chat(&self, id: i64, chat: &str) {
        let _ = self.conn.lock().execute("UPDATE meetings SET chat=?, updated_at=? WHERE id=?", params![chat, now_utc_ms(), id]);
    }

    pub fn delete_meeting(&self, id: i64) {
        let c = self.conn.lock();
        let sync_id: Option<String> = c
            .query_row("SELECT COALESCE(sync_id,'') FROM meetings WHERE id=?", [id], |r| r.get(0))
            .optional()
            .unwrap_or(None)
            .filter(|s: &String| !s.is_empty());
        let _ = c.execute("DELETE FROM meetings WHERE id=?", [id]);
        if let Err(e) = c.execute("DELETE FROM meeting_fts WHERE rowid=?", [id]) {
            self.fts_failed("delete", e);
        }
        if let Some(sid) = sync_id {
            let _ = c.execute(
                "INSERT INTO sync_tombstones(kind,key,deleted_at) VALUES('meeting',?1,?2)
                 ON CONFLICT(kind,key) DO UPDATE SET deleted_at=MAX(deleted_at, excluded.deleted_at)",
                params![sid, now_utc_ms()],
            );
        }
    }

    /// Rewrite the index without the deleted meetings' words (a delete leaves a tombstone until
    /// segments merge; with secure_delete the freed pages are zeroed) and truncate the WAL.
    pub fn compact_search(&self) {
        let c = self.conn.lock();
        if let Err(e) = c.execute("INSERT INTO meeting_fts(meeting_fts) VALUES('optimize')", []) {
            self.fts_failed("optimize", e);
        }
        let _ = c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }

    /// First launch after an update (or after drift): index every meeting. Runs on its own thread;
    /// the lock is released between batches of 5 so a dictation never waits long for the store.
    pub fn backfill_search(&self) {
        let t = std::time::Instant::now();
        let (version, meetings, indexed) = {
            let c = self.conn.lock();
            let version: Option<String> = c.query_row("SELECT v FROM kv WHERE k='fts'", [], |r| r.get(0)).optional().unwrap_or(None);
            let meetings: i64 = c.query_row("SELECT count(*) FROM meetings", [], |r| r.get(0)).unwrap_or(0);
            let indexed = c.query_row("SELECT count(*) FROM meeting_fts_docsize", [], |r| r.get::<_, i64>(0));
            (version, meetings, indexed)
        };
        let indexed = match indexed {
            Ok(n) => n,
            Err(e) => return self.fts_failed("backfill", e),
        };
        if version.as_deref() == Some(crate::search::SEARCH_VERSION) && meetings == indexed {
            return;
        }
        let ids: Vec<i64> = {
            let c = self.conn.lock();
            if let Err(e) = c.execute("INSERT INTO meeting_fts(meeting_fts) VALUES('delete-all')", []) {
                return self.fts_failed("backfill", e);
            }
            let Ok(mut st) = c.prepare("SELECT id FROM meetings ORDER BY id") else {
                return;
            };
            let Ok(rows) = st.query_map([], |r| r.get(0)) else {
                return;
            };
            rows.filter_map(Result::ok).collect()
        };
        for batch in ids.chunks(5) {
            let c = self.conn.lock();
            let r = c.unchecked_transaction().and_then(|tx| {
                for id in batch {
                    index_row(&tx, *id)?;
                }
                tx.commit()
            });
            if let Err(e) = r {
                return self.fts_failed("backfill", e);
            }
        }
        self.kv_set("fts", crate::search::SEARCH_VERSION);
        crate::log::log(format!("search index: {} meetings in {} ms", ids.len(), t.elapsed().as_millis()));
    }

    /// (id, bm25) best first, finished meetings only. bm25 is smaller-is-better. Weights: title 6,
    /// people 3, notes 4, said 1, joined 0.5.
    pub fn search_meetings(&self, match_expr: &str, limit: usize) -> Vec<(i64, f64)> {
        let c = self.conn.lock();
        let hits: Vec<(i64, f64)> = match c.prepare(
            "SELECT rowid, bm25(meeting_fts, 6.0, 3.0, 4.0, 1.0, 0.5) FROM meeting_fts WHERE meeting_fts MATCH ?1 ORDER BY 2 LIMIT ?2",
        ) {
            Ok(mut st) => match st.query_map(params![match_expr, limit as i64], |r| Ok((r.get(0)?, r.get(1)?))) {
                Ok(rows) => rows.filter_map(Result::ok).collect(),
                Err(e) => {
                    self.fts_failed("query", e);
                    return Vec::new();
                }
            },
            Err(e) => {
                self.fts_failed("query", e);
                return Vec::new();
            }
        };
        if hits.is_empty() {
            return hits;
        }
        // Live meetings (still recording, or being resumed) and deleted ones are not results.
        let list = hits.iter().map(|(id, _)| id.to_string()).collect::<Vec<_>>().join(",");
        let finished: std::collections::HashSet<i64> = c
            .prepare(&format!("SELECT id FROM meetings WHERE COALESCE(live,0)=0 AND id IN ({list})"))
            .and_then(|mut st| st.query_map([], |r| r.get(0)).map(|rows| rows.filter_map(Result::ok).collect()))
            .unwrap_or_default();
        hits.into_iter().filter(|(id, _)| finished.contains(id)).collect()
    }

    pub fn kv_get(&self, k: &str) -> Option<String> {
        self.conn.lock().query_row("SELECT v FROM kv WHERE k=?", [k], |r| r.get(0)).optional().unwrap_or(None)
    }

    pub fn kv_set(&self, k: &str, v: &str) {
        let r = self.conn.lock().execute("INSERT INTO kv(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v", params![k, v]);
        if let Err(e) = r {
            crate::log::log(format!("kv write failed ({e})"));
        }
    }

    pub fn kv_delete(&self, k: &str) {
        let _ = self.conn.lock().execute("DELETE FROM kv WHERE k=?", [k]);
    }

    pub fn vocab(&self) -> Vec<String> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare("SELECT term FROM vocab ORDER BY term") else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| r.get(0)) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }
    pub fn add_vocab(&self, term: &str) {
        let term = term.trim();
        if !term.is_empty() {
            let c = self.conn.lock();
            let now = now_utc_ms();
            let _ = c.execute(
                "INSERT INTO vocab(term,updated_at) VALUES(?1,?2) ON CONFLICT(term) DO UPDATE SET updated_at=excluded.updated_at",
                params![term, now],
            );
            let _ = c.execute("DELETE FROM sync_tombstones WHERE kind='vocab' AND key=?", [term]);
        }
    }
    pub fn remove_vocab(&self, term: &str) {
        let c = self.conn.lock();
        let _ = c.execute("DELETE FROM vocab WHERE term=?", [term]);
        let _ = c.execute(
            "INSERT INTO sync_tombstones(kind,key,deleted_at) VALUES('vocab',?1,?2)
             ON CONFLICT(kind,key) DO UPDATE SET deleted_at=MAX(deleted_at, excluded.deleted_at)",
            params![term, now_utc_ms()],
        );
    }

    /// Top learned right-hand terms from `fixes` to bias Whisper's initial_prompt toward the user's
    /// real names, jargon, and spelling preferences.
    pub fn learned_terms(&self, limit: usize) -> Vec<String> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare("SELECT right FROM fixes ORDER BY hits DESC, rowid DESC LIMIT ?") else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([limit as i64], |r| r.get::<_, String>(0)) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok)
            .filter(|t| {
                let trimmed = t.trim();
                trimmed.chars().count() >= 2 && trimmed.split_whitespace().count() <= 3
            })
            .collect()
    }

    /// Distinct attendee names from recent meetings so Whisper recognizes recurring coworkers.
    pub fn recent_people(&self, limit: usize) -> Vec<String> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare(
            "SELECT COALESCE(people,'') FROM meetings WHERE COALESCE(people,'')<>'' ORDER BY id DESC LIMIT 20",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for row in rows.filter_map(Result::ok) {
            for name in row.split(" | ").map(str::trim).filter(|n| n.chars().count() >= 2) {
                let key = name.to_lowercase();
                if seen.insert(key) {
                    out.push(name.to_string());
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
        }
        out
    }

    /// Most-used learned (wrong, right) pairs so the LLM cleanup step knows user-specific accent corrections.
    pub fn top_fixes(&self, limit: usize) -> Vec<(String, String)> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare("SELECT wrong, right FROM fixes ORDER BY hits DESC, rowid DESC LIMIT ?") else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([limit as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    pub fn fixes(&self) -> Vec<Fix> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare("SELECT wrong,right,hits FROM fixes ORDER BY hits DESC, wrong") else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| Ok(Fix { wrong: r.get(0)?, right: r.get(1)?, hits: r.get(2)? })) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }
    pub fn add_fix(&self, wrong: &str, right: &str) {
        let (w, r) = (wrong.trim(), right.trim());
        if w.is_empty() || r.is_empty() {
            return;
        }
        let c = self.conn.lock();
        let now = now_utc_ms();
        let _ = c.execute(
            "INSERT INTO fixes(wrong,right,hits,updated_at) VALUES(?,?,0,?) ON CONFLICT(wrong) DO UPDATE SET right=excluded.right, updated_at=excluded.updated_at",
            params![w, r, now],
        );
        let _ = c.execute("DELETE FROM sync_tombstones WHERE kind='fix' AND key=?", [w]);
    }
    pub fn remove_fix(&self, wrong: &str) {
        let c = self.conn.lock();
        let _ = c.execute("DELETE FROM fixes WHERE wrong=?", [wrong]);
        let _ = c.execute(
            "INSERT INTO sync_tombstones(kind,key,deleted_at) VALUES('fix',?1,?2)
             ON CONFLICT(kind,key) DO UPDATE SET deleted_at=MAX(deleted_at, excluded.deleted_at)",
            params![wrong, now_utc_ms()],
        );
    }

    /// Replace every learned wrong→right phrase in a single longest-first, case-insensitive pass
    /// (never cascading) and record hit counts once.
    pub fn apply_fixes(&self, text: &str) -> String {
        let fixes = self.fixes();
        let (out, counts) = apply_fixes_single_pass(text, &fixes);
        if !counts.is_empty() {
            let c = self.conn.lock();
            for (wrong, n) in counts {
                let _ = c.execute("UPDATE fixes SET hits=hits+? WHERE wrong=?", params![n as i64, wrong]);
            }
        }
        out
    }

    /// Same single-pass replacement as `apply_fixes`, without incrementing DB hit counters (safe
    /// to run on live preview chunks or a post-LLM polish pass).
    pub fn apply_fixes_preview(&self, text: &str) -> String {
        let fixes = self.fixes();
        apply_fixes_single_pass(text, &fixes).0
    }

    pub fn training_stats(&self) -> TrainingStats {
        let c = self.conn.lock();
        let (samples, seconds): (i64, f64) = c
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(secs),0) FROM history WHERE corrected IS NOT NULL AND audio IS NOT NULL",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or((0, 0.0));
        let total_dictations = c.query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0)).unwrap_or(0);
        TrainingStats { samples, seconds, total_dictations }
    }

    // ---------- cross-device sync queries ----------

    /// All finished meetings eligible for cross-device sync (excludes active live recordings and
    /// rows whose initial note generation is still in flight).
    pub fn sync_finished_meetings(&self) -> Vec<SyncMeetingRow> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare(
            "SELECT id, COALESCE(sync_id,''), ts, COALESCE(created_at,0), COALESCE(updated_at,0),
                    secs, COALESCE(title,''), COALESCE(transcript,'[]'), COALESCE(notes,''),
                    COALESCE(my_notes,''), COALESCE(chat,'[]'), COALESCE(people,''),
                    COALESCE(cal,''), COALESCE(template,'')
             FROM meetings
             WHERE COALESCE(live,0)=0
               AND COALESCE(sync_id,'')<>''
               AND NOT (trim(COALESCE(title,''))='' AND trim(COALESCE(notes,''))='')
             ORDER BY created_at DESC, id DESC",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| {
            Ok(SyncMeetingRow {
                id: r.get(0)?,
                sync_id: r.get(1)?,
                ts: r.get(2)?,
                created_at: r.get(3)?,
                updated_at: r.get(4)?,
                secs: r.get(5)?,
                title: r.get(6)?,
                transcript: r.get(7)?,
                notes: r.get(8)?,
                my_notes: r.get(9)?,
                chat: r.get(10)?,
                people: r.get(11)?,
                cal: r.get(12)?,
                template: r.get(13)?,
            })
        }) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    /// Upsert a synced meeting by `sync_id`. Never overwrites a row currently marked live.
    pub fn sync_upsert_meeting(&self, row: &SyncMeetingRow) -> rusqlite::Result<Option<i64>> {
        let c = self.conn.lock();
        let existing: Option<(i64, i64)> = c
            .query_row(
                "SELECT id, COALESCE(live,0) FROM meetings WHERE sync_id=?",
                [&row.sync_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let id = match existing {
            Some((_, live)) if live > 0 => return Ok(None),
            Some((id, _)) => {
                c.execute(
                    "UPDATE meetings
                     SET ts=?1, created_at=?2, updated_at=?3, secs=?4, title=?5, transcript=?6,
                         notes=?7, my_notes=?8, chat=?9, people=?10, cal=?11, template=?12
                     WHERE id=?13",
                    params![
                        row.ts, row.created_at, row.updated_at, row.secs, row.title, row.transcript,
                        row.notes, row.my_notes, row.chat, row.people, row.cal, row.template, id
                    ],
                )?;
                id
            }
            None => {
                c.execute(
                    "INSERT INTO meetings(ts,secs,title,transcript,notes,my_notes,chat,people,cal,template,live,sync_id,created_at,updated_at)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,0,?11,?12,?13)",
                    params![
                        row.ts, row.secs, row.title, row.transcript, row.notes, row.my_notes,
                        row.chat, row.people, row.cal, row.template, row.sync_id, row.created_at, row.updated_at
                    ],
                )?;
                c.last_insert_rowid()
            }
        };
        let _ = c.execute(
            "DELETE FROM sync_tombstones WHERE kind='meeting' AND key=?1 AND deleted_at<=?2",
            params![row.sync_id, row.updated_at],
        );
        self.reindex(&c, id);
        Ok(Some(id))
    }

    /// Insert a conflict-preserved copy of a meeting with a brand-new `sync_id`.
    pub fn sync_insert_conflict_copy(&self, row: &SyncMeetingRow) -> rusqlite::Result<(i64, String)> {
        let c = self.conn.lock();
        let new_sid = new_uuid_v4();
        let now = now_utc_ms();
        c.execute(
            "INSERT INTO meetings(ts,secs,title,transcript,notes,my_notes,chat,people,cal,template,live,sync_id,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,0,?11,?12,?13)",
            params![
                row.ts, row.secs, row.title, row.transcript, row.notes, row.my_notes,
                row.chat, row.people, row.cal, row.template, new_sid, row.created_at, now
            ],
        )?;
        let id = c.last_insert_rowid();
        self.reindex(&c, id);
        Ok((id, new_sid))
    }

    /// Apply a remote meeting tombstone: deletes the local row (unless live), records tombstone,
    /// and returns `Some(ts)` when a local row was deleted and no split sibling still uses its WAV.
    pub fn sync_delete_meeting_by_sync_id(&self, sync_id: &str, deleted_at: i64) -> Option<String> {
        let c = self.conn.lock();
        let existing: Option<(i64, i64, String)> = c
            .query_row("SELECT id, COALESCE(live,0), ts FROM meetings WHERE sync_id=?", [sync_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()
            .unwrap_or(None);
        let mut deleted_ts = None;
        if let Some((id, live, ts)) = existing {
            if live > 0 {
                return None;
            }
            let siblings: i64 = c
                .query_row("SELECT COUNT(*) FROM meetings WHERE ts=?1 AND id!=?2", params![ts, id], |r| r.get(0))
                .unwrap_or(0);
            let _ = c.execute("DELETE FROM meetings WHERE id=?", [id]);
            if let Err(e) = c.execute("DELETE FROM meeting_fts WHERE rowid=?", [id]) {
                self.fts_failed("delete", e);
            }
            if siblings == 0 {
                deleted_ts = Some(ts);
            } else {
                deleted_ts = Some(String::new());
            }
        }
        let _ = c.execute(
            "INSERT INTO sync_tombstones(kind,key,deleted_at) VALUES('meeting',?1,?2)
             ON CONFLICT(kind,key) DO UPDATE SET deleted_at=MAX(deleted_at, excluded.deleted_at)",
            params![sync_id, deleted_at],
        );
        deleted_ts
    }

    pub fn sync_vocab_all(&self) -> Vec<SyncVocabRow> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare("SELECT term, COALESCE(updated_at,0) FROM vocab ORDER BY term") else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| Ok(SyncVocabRow { term: r.get(0)?, updated_at: r.get(1)? })) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    pub fn sync_upsert_vocab(&self, term: &str, updated_at: i64) {
        let term = term.trim();
        if term.is_empty() {
            return;
        }
        let c = self.conn.lock();
        let _ = c.execute(
            "INSERT INTO vocab(term,updated_at) VALUES(?1,?2) ON CONFLICT(term) DO UPDATE SET updated_at=MAX(updated_at, excluded.updated_at)",
            params![term, updated_at],
        );
        let _ = c.execute("DELETE FROM sync_tombstones WHERE kind='vocab' AND key=?1 AND deleted_at<=?2", params![term, updated_at]);
    }

    pub fn sync_delete_vocab(&self, term: &str, deleted_at: i64) {
        let c = self.conn.lock();
        let _ = c.execute("DELETE FROM vocab WHERE term=?", [term]);
        let _ = c.execute(
            "INSERT INTO sync_tombstones(kind,key,deleted_at) VALUES('vocab',?1,?2)
             ON CONFLICT(kind,key) DO UPDATE SET deleted_at=MAX(deleted_at, excluded.deleted_at)",
            params![term, deleted_at],
        );
    }

    pub fn sync_fixes_all(&self) -> Vec<SyncFixRow> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare("SELECT wrong, right, hits, COALESCE(updated_at,0) FROM fixes ORDER BY wrong") else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map([], |r| {
            Ok(SyncFixRow { wrong: r.get(0)?, right: r.get(1)?, hits: r.get(2)?, updated_at: r.get(3)? })
        }) else {
            return Vec::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    pub fn sync_upsert_fix(&self, wrong: &str, right: &str, hits: i64, updated_at: i64) {
        let (w, r) = (wrong.trim(), right.trim());
        if w.is_empty() || r.is_empty() {
            return;
        }
        let c = self.conn.lock();
        let _ = c.execute(
            "INSERT INTO fixes(wrong,right,hits,updated_at) VALUES(?1,?2,?3,?4)
             ON CONFLICT(wrong) DO UPDATE SET right=excluded.right, hits=MAX(hits, excluded.hits), updated_at=MAX(updated_at, excluded.updated_at)",
            params![w, r, hits, updated_at],
        );
        let _ = c.execute("DELETE FROM sync_tombstones WHERE kind='fix' AND key=?1 AND deleted_at<=?2", params![w, updated_at]);
    }

    pub fn sync_delete_fix(&self, wrong: &str, deleted_at: i64) {
        let c = self.conn.lock();
        let _ = c.execute("DELETE FROM fixes WHERE wrong=?", [wrong]);
        let _ = c.execute(
            "INSERT INTO sync_tombstones(kind,key,deleted_at) VALUES('fix',?1,?2)
             ON CONFLICT(kind,key) DO UPDATE SET deleted_at=MAX(deleted_at, excluded.deleted_at)",
            params![wrong, deleted_at],
        );
    }

    pub fn sync_tombstones(&self, kind: &str) -> std::collections::HashMap<String, i64> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare("SELECT key, deleted_at FROM sync_tombstones WHERE kind=?") else {
            return std::collections::HashMap::new();
        };
        let Ok(rows) = st.query_map([kind], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) else {
            return std::collections::HashMap::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    pub fn sync_record_tombstone(&self, kind: &str, key: &str, deleted_at: i64) {
        let _ = self.conn.lock().execute(
            "INSERT INTO sync_tombstones(kind,key,deleted_at) VALUES(?1,?2,?3)
             ON CONFLICT(kind,key) DO UPDATE SET deleted_at=MAX(deleted_at, excluded.deleted_at)",
            params![kind, key, deleted_at],
        );
    }

    pub fn sync_clear_tombstone(&self, kind: &str, key: &str) {
        let _ = self.conn.lock().execute("DELETE FROM sync_tombstones WHERE kind=?1 AND key=?2", params![kind, key]);
    }

    pub fn sync_prune_old_tombstones(&self, cutoff_ms: i64) {
        let _ = self.conn.lock().execute("DELETE FROM sync_tombstones WHERE deleted_at < ?", [cutoff_ms]);
    }

    pub fn sync_state_map(&self, kind: &str) -> std::collections::HashMap<String, SyncStateRow> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare("SELECT key, remote_etag, synced_at, content_hash FROM sync_state WHERE kind=?") else {
            return std::collections::HashMap::new();
        };
        let Ok(rows) = st.query_map([kind], |r| {
            Ok((
                r.get::<_, String>(0)?,
                SyncStateRow { remote_etag: r.get(1)?, synced_at: r.get(2)?, content_hash: r.get(3)? },
            ))
        }) else {
            return std::collections::HashMap::new();
        };
        rows.filter_map(Result::ok).collect()
    }

    pub fn sync_state_upsert(&self, kind: &str, key: &str, remote_etag: &str, synced_at: i64, content_hash: &str) {
        let _ = self.conn.lock().execute(
            "INSERT INTO sync_state(kind,key,remote_etag,synced_at,content_hash) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(kind,key) DO UPDATE SET remote_etag=excluded.remote_etag, synced_at=excluded.synced_at, content_hash=excluded.content_hash",
            params![kind, key, remote_etag, synced_at, content_hash],
        );
    }

    pub fn sync_state_delete(&self, kind: &str, key: &str) {
        let _ = self.conn.lock().execute("DELETE FROM sync_state WHERE kind=?1 AND key=?2", params![kind, key]);
    }

    pub fn sync_state_clear_all(&self) {
        let _ = self.conn.lock().execute("DELETE FROM sync_state", []);
    }

    pub fn sync_tombstones_clear_all(&self) {
        let _ = self.conn.lock().execute("DELETE FROM sync_tombstones", []);
    }
}

/// Index one meeting (no transaction of its own: the caller holds one). The indexed text is folded;
/// `said` is only what was said, without times or speaker labels.
fn index_row(c: &Connection, id: i64) -> rusqlite::Result<()> {
    use crate::search::{fold, joined_compounds};
    c.execute("DELETE FROM meeting_fts WHERE rowid=?1", [id])?;
    let row = c
        .query_row(
            "SELECT COALESCE(title,''),COALESCE(cal,''),COALESCE(people,''),COALESCE(notes,''),COALESCE(my_notes,''),COALESCE(transcript,'') FROM meetings WHERE id=?",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?)),
        )
        .optional()?;
    let Some((title, cal, people, notes, mine, transcript)) = row else { return Ok(()) };
    let segs: Vec<crate::meeting::Segment> = serde_json::from_str(&transcript).unwrap_or_default();
    let said = segs.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join("\n");
    let (title, people, notes) = (format!("{title}\n{cal}"), people.replace(" | ", "\n"), format!("{notes}\n{mine}"));
    let joined = joined_compounds(&[title.as_str(), people.as_str(), notes.as_str(), said.as_str()].join("\n"));
    c.execute(
        "INSERT INTO meeting_fts(rowid,title,people,notes,said,joined) VALUES(?1,?2,?3,?4,?5,?6)",
        params![id, fold(&title), fold(&people), fold(&notes), fold(&said), joined],
    )?;
    Ok(())
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '\u{200c}' || c == '\''
}

fn is_cjk_char(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}')
}

fn fold_fix_char(c: char) -> char {
    match c {
        '\u{064A}' | '\u{0649}' => '\u{06CC}',
        '\u{0643}' => '\u{06A9}',
        'ς' => 'σ',
        'ά' | 'Ά' => 'α',
        'έ' | 'Έ' => 'ε',
        'ή' | 'Ή' => 'η',
        'ί' | 'Ί' | 'ϊ' | 'Ϊ' | 'ΐ' => 'ι',
        'ό' | 'Ό' => 'ο',
        'ύ' | 'Ύ' | 'ϋ' | 'Ϋ' | 'ΰ' => 'υ',
        'ώ' | 'Ώ' => 'ω',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

fn preserve_case(orig_first: char, replacement: &str) -> String {
    if orig_first.is_uppercase()
        && !replacement.chars().any(char::is_uppercase)
        && replacement.chars().next().is_some_and(char::is_lowercase)
    {
        let mut chars = replacement.chars();
        if let Some(first) = chars.next() {
            let mut s = first.to_uppercase().to_string();
            s.push_str(chars.as_str());
            return s;
        }
    }
    replacement.to_string()
}

/// Single-pass, longest-first, case-insensitive, Arabic/Persian `ك/ي` folded whole-word replacement.
/// Never re-scans already-emitted replacements, preventing cascading / double-expansion bugs.
fn apply_fixes_single_pass(text: &str, fixes: &[Fix]) -> (String, Vec<(String, usize)>) {
    if text.is_empty() || fixes.is_empty() {
        return (text.to_string(), Vec::new());
    }
    let mut prepared: Vec<(&Fix, Vec<char>, bool)> = fixes
        .iter()
        .filter(|f| {
            let w = f.wrong.trim();
            let r = f.right.trim();
            !w.is_empty()
                && !r.is_empty()
                && w.chars().count() <= 80
                && r.chars().count() <= 120
                && !w.chars().any(|c| c.is_control())
                && !r.chars().any(|c| c.is_control())
        })
        .map(|f| {
            let folded_chars: Vec<char> = f.wrong.chars().map(fold_fix_char).collect();
            let cjk_phrase = folded_chars.len() >= 2 && folded_chars.iter().any(|&c| is_cjk_char(c));
            (f, folded_chars, cjk_phrase)
        })
        .collect();
    prepared.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| b.0.hits.cmp(&a.0.hits)));

    let chars: Vec<char> = text.chars().collect();
    let folded: Vec<char> = chars.iter().map(|&c| fold_fix_char(c)).collect();
    let mut out = String::with_capacity(text.len());
    let mut hits: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut i = 0usize;
    while i < chars.len() {
        let word_start = i == 0 || !is_word_char(chars[i - 1]);
        let mut matched = false;
        for (f, wchars, cjk_phrase) in &prepared {
            let wlen = wchars.len();
            if !*cjk_phrase && !word_start {
                continue;
            }
            if i + wlen <= chars.len() && folded[i..i + wlen] == wchars[..] {
                let after_ok = *cjk_phrase || i + wlen == chars.len() || !is_word_char(chars[i + wlen]);
                if after_ok {
                    out.push_str(&preserve_case(chars[i], &f.right));
                    *hits.entry(f.wrong.clone()).or_insert(0) += 1;
                    i += wlen;
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            out.push(chars[i]);
            i += 1;
        }
    }
    let mut counts: Vec<(String, usize)> = hits.into_iter().collect();
    counts.sort_by(|a, b| a.0.cmp(&b.0));
    (out, counts)
}

/// Whole-word, case-insensitive single-rule helper (kept for targeted tests and callers).
#[cfg(test)]
fn replace_words(text: &str, wrong: &str, right: &str) -> (String, usize) {
    let f = Fix { wrong: wrong.to_string(), right: right.to_string(), hits: 0 };
    let (out, counts) = apply_fixes_single_pass(text, &[f]);
    let n = counts.into_iter().map(|(_, c)| c).sum();
    (out, n)
}

/// Tokenize text into words, preserving internal dots and hyphens inside technical tokens like
/// `Node.js`, `ASP.NET`, or `gpt-4o`, while stripping outer punctuation.
fn words(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let internal_join = (c == '.' || c == '-')
            && !cur.is_empty()
            && chars.get(i + 1).is_some_and(|n| n.is_alphanumeric());
        if is_word_char(c) || internal_join {
            cur.push(c);
        } else if !cur.is_empty() {
            let trimmed = cur.trim_matches(|ch: char| ch == '\'' || ch == '.' || ch == '-');
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
            cur.clear();
        }
    }
    if !cur.is_empty() {
        let trimmed = cur.trim_matches(|ch: char| ch == '\'' || ch == '.' || ch == '-');
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    out
}

const LEARN_STOPWORDS: &[&str] = &[
    "a", "an", "the", "to", "of", "in", "on", "at", "is", "are", "was", "were", "be", "been",
    "and", "or", "but", "not", "for", "with", "this", "that", "it", "he", "she", "we", "they",
    "you", "i", "my", "our", "your", "his", "her", "their", "do", "does", "did", "has", "have",
    "had", "can", "will", "would", "could", "should", "from", "by", "as", "if", "so", "no", "yes",
    "me", "us", "him", "them", "all", "one", "two", "new", "now", "get", "go", "up", "out", "just",
    "like", "what", "when", "where", "who", "how", "why", "about", "into", "over", "also", "then",
    "و", "در", "به", "از", "که", "را", "رو", "با", "این", "آن", "اون", "برای", "تا", "است", "هست",
    "بود", "شد", "من", "ما", "تو", "شما", "او", "هم", "یا", "اما", "ولی", "یک", "هر", "همه",
    "el", "la", "los", "las", "de", "del", "en", "que", "por", "para", "con", "un", "una",
    "le", "les", "des", "du", "dans", "pour", "avec", "sur", "est", "une",
    "der", "die", "das", "ein", "eine", "und", "oder", "mit", "von", "zu",
    "ο", "η", "το", "οι", "τα", "του", "της", "των", "τον", "την", "και", "ή", "με", "σε", "από", "για", "που", "ότι", "είναι", "να", "θα", "δεν",
    "的", "了", "在", "是", "我", "有", "和", "就", "不", "人", "都", "一", "一个", "上", "也", "很", "到", "说", "要", "去", "你", "会", "着", "没有",
    "في", "من", "على", "إلى", "عن", "مع", "هذا", "هذه",
];

fn script_bits(s: &str) -> u8 {
    let mut bits = 0u8;
    for c in s.chars() {
        if c.is_ascii_alphabetic() {
            bits |= 1;
        } else if ('\u{0600}'..='\u{06FF}').contains(&c) {
            bits |= 2;
        } else if matches!(c, '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}') {
            bits |= 4;
        } else if is_cjk_char(c) {
            bits |= 8;
        } else if c.is_alphabetic() {
            bits |= 16;
        }
    }
    bits
}

fn is_cross_script(a: &str, b: &str) -> bool {
    let (sa, sb) = (script_bits(a), script_bits(b));
    sa != 0 && sb != 0 && sa != sb
}

fn looks_like_name_or_term(s: &str) -> bool {
    let mut has_upper = false;
    let mut has_tech = false;
    for c in s.chars() {
        if c.is_uppercase() {
            has_upper = true;
        }
        if c.is_ascii_digit() || c == '.' || c == '-' || c == '_' {
            has_tech = true;
        }
    }
    has_upper || has_tech
}

fn levenshtein_sim(a: &str, b: &str) -> f32 {
    let ac: Vec<char> = a.chars().filter(|c| !c.is_whitespace() && *c != '\u{200c}' && *c != '.' && *c != '-').map(fold_fix_char).collect();
    let bc: Vec<char> = b.chars().filter(|c| !c.is_whitespace() && *c != '\u{200c}' && *c != '.' && *c != '-').map(fold_fix_char).collect();
    let max_len = ac.len().max(bc.len());
    if max_len == 0 {
        return 1.0;
    }
    let mut prev: Vec<usize> = (0..=bc.len()).collect();
    let mut cur = vec![0usize; bc.len() + 1];
    for (i, &ca) in ac.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &cb) in bc.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    1.0 - (prev[bc.len()] as f32 / max_len as f32)
}

/// Rough consonant skeleton so accent-driven phonetic substitutions ("bison"→"Python", "vork"→"work",
/// "seeda"→"Seda") are recognized as mishearings while unrelated edits ("store"→"office") are rejected.
fn phonetic_skeleton(s: &str) -> String {
    let mut out = String::new();
    let mut prev = '\0';
    for c in s.chars().flat_map(char::to_lowercase) {
        let mapped = match c {
            'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'h' | ' ' | '.' | '-' | '\'' => continue,
            'b' | 'p' => 'p',
            'c' | 'k' | 'q' => 'k',
            'd' | 't' => 't',
            'f' | 'v' | 'w' => 'f',
            'g' | 'j' => 'g',
            's' | 'z' | 'x' => 's',
            'm' | 'n' => 'n',
            'l' | 'r' => 'r',
            _ if c.is_alphanumeric() => fold_fix_char(c),
            _ => continue,
        };
        if mapped != prev {
            out.push(mapped);
            prev = mapped;
        }
    }
    out
}

fn should_auto_learn(wrong: &str, right: &str) -> bool {
    let (w, r) = (wrong.trim(), right.trim());
    if w.is_empty() || r.is_empty() || w == r {
        return false;
    }
    let wl = w.to_lowercase();
    let rl = r.to_lowercase();
    let w_words: Vec<&str> = w.split_whitespace().collect();
    let r_words: Vec<&str> = r.split_whitespace().collect();
    // Never learn pure stopword rewrites ("a" → "the", "و" → "یا").
    if w_words.len() == 1 && (LEARN_STOPWORDS.contains(&wl.as_str()) || (w.is_ascii() && w.chars().count() < 3)) {
        return false;
    }
    if w_words.iter().all(|t| LEARN_STOPWORDS.contains(&t.to_lowercase().as_str())) {
        return false;
    }
    // Reject pure word-expansion edits ("AI" → "AI assistant") that add words around an unchanged term.
    if r_words.len() > w_words.len() && r_words.iter().any(|rw| rw.eq_ignore_ascii_case(w)) {
        return false;
    }
    // Case-only fix ("seda" → "Seda", "postgres" → "PostgreSQL"): keep if target adds capitalization.
    if wl == rl {
        return looks_like_name_or_term(r);
    }
    // Cross-script fix (e.g. Persian phonetic spelling → English word or mixed): always valuable!
    if is_cross_script(w, r) {
        return true;
    }
    // High edit similarity (catches accents, compound splits like "node js"→"Node.js", typos).
    let sim = levenshtein_sim(w, r);
    if sim >= 0.44 {
        return true;
    }
    // Phonetic skeleton similarity (catches heavy accent consonant shifts like "bison"→"Python").
    let (pw, pr) = (phonetic_skeleton(w), phonetic_skeleton(r));
    if pw.chars().count() >= 2 && pr.chars().count() >= 2 && levenshtein_sim(&pw, &pr) >= 0.60 {
        return true;
    }
    false
}

/// Word-level LCS diff; every replaced run of 1–3 words that looks like an actual mishearing,
/// accent substitution, or casing/script fix becomes a `(wrong, right)` pair.
fn diff_substitutions(a: &str, b: &str) -> Vec<(String, String)> {
    let (a_all, b_all) = (words(a), words(b));
    // Strip unchanged prefix and suffix so small edits inside long meeting notes stay O(1).
    let mut prefix = 0usize;
    while prefix < a_all.len() && prefix < b_all.len() && a_all[prefix] == b_all[prefix] {
        prefix += 1;
    }
    let mut a_end = a_all.len();
    let mut b_end = b_all.len();
    while a_end > prefix && b_end > prefix && a_all[a_end - 1] == b_all[b_end - 1] {
        a_end -= 1;
        b_end -= 1;
    }
    let a = &a_all[prefix..a_end];
    let b = &b_all[prefix..b_end];
    let (n, m) = (a.len(), b.len());
    // Cap DP matrix to ~1 MB (250k u32 cells) so pasting/rewriting huge documents never stalls or OOMs.
    if n == 0 || m == 0 || n.saturating_mul(m) > 250_000 {
        return Vec::new();
    }
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] { dp[i + 1][j + 1] + 1 } else { dp[i + 1][j].max(dp[i][j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    let (mut da, mut db): (Vec<&str>, Vec<&str>) = (vec![], vec![]);
    let flush = |da: &mut Vec<&str>, db: &mut Vec<&str>, out: &mut Vec<(String, String)>| {
        if !da.is_empty() && !db.is_empty() && da.len() <= 3 && db.len() <= 3 {
            let wrong = da.join(" ");
            let right = db.join(" ");
            if should_auto_learn(&wrong, &right) {
                out.push((wrong, right));
            }
        }
        da.clear();
        db.clear();
    };
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            flush(&mut da, &mut db, &mut out);
            i += 1;
            j += 1;
        } else if j < m && (i == n || dp[i][j + 1] >= dp[i + 1][j]) {
            db.push(&b[j]);
            j += 1;
        } else {
            da.push(&a[i]);
            i += 1;
        }
    }
    flush(&mut da, &mut db, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn learns_substitutions() {
        let got = diff_substitutions("همه‌ی تزها پس شدن", "همه‌ی تست‌ها pass شدن");
        assert_eq!(got, vec![("تزها پس".to_string(), "تست‌ها pass".to_string())]);
    }

    fn segs(lines: &[(&str, &str)]) -> String {
        let v: Vec<crate::meeting::Segment> = lines
            .iter()
            .enumerate()
            .map(|(i, (who, text))| crate::meeting::Segment { who: who.to_string(), start: i as f32 * 5.0, end: i as f32 * 5.0 + 4.0, text: text.to_string() })
            .collect();
        serde_json::to_string(&v).unwrap()
    }

    fn find(store: &Store, q: &str) -> Vec<i64> {
        let e = crate::search::match_expr(q, crate::search::Mode::All).unwrap();
        store.search_meetings(&e, 10).into_iter().map(|h| h.0).collect()
    }

    #[test]
    fn search_on_a_new_database() {
        use crate::search::{match_expr, Mode};
        let store = Store::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let id = store.begin_meeting("2026-11-11T09:44:02+03:30");
        let transcript = segs(&[("Sam", "the staging server is green"), ("Them", "ما این کار را می\u{200C}کنیم")]);
        store.update_meeting_recording(id, 1860.0, &transcript, "- ask Sam about Q3");
        // Still recording: not a result yet.
        assert!(find(&store, "staging").is_empty());
        store.set_meeting_live(id, false);
        store.set_meeting_notes(id, "برنامه کیفیت", "## Release\n- Thursday");
        assert_eq!(find(&store, "staging"), vec![id], "a word that was said");
        assert_eq!(find(&store, "میکنیم"), vec![id], "typed without the ZWNJ");
        assert_eq!(find(&store, "می\u{200C}کنیم"), vec![id], "typed with the ZWNJ");
        assert_eq!(find(&store, "كيفيت"), vec![id], "Arabic kaf and yeh");
        assert_eq!(find(&store, "thurs"), vec![id], "notes, by prefix");
        assert_eq!(find(&store, "q3"), vec![id], "my notes");
        assert!(find(&store, "budget").is_empty());
        // Whatever the user types, SQLite accepts the expression.
        for q in ["\"x\" OR (", "NOT", "AND OR NEAR", "a*b", "(", "'", "-staging", "v2.1", "NEAR(staging green)", "title:staging", "^green", "می\u{200C}کنیم کتابها"] {
            for mode in [Mode::All, Mode::Any] {
                if let Some(e) = match_expr(q, mode) {
                    store.search_meetings(&e, 10);
                }
            }
        }
        assert!(!store.fts_warned.load(Ordering::SeqCst), "a query was rejected");
        assert_eq!(store.search_meetings(&match_expr("what did we say about the staging server", Mode::Any).unwrap(), 10).len(), 1);
        // Renamed: the new title is found.
        store.set_meeting_notes(id, "Launch checklist", "");
        assert_eq!(find(&store, "checklist"), vec![id]);
        assert!(find(&store, "كيفيت").is_empty());
        store.delete_meeting(id);
        assert!(find(&store, "staging").is_empty());
        store.compact_search();
        assert!(!store.fts_warned.load(Ordering::SeqCst));
    }

    #[test]
    fn migrates_a_0_3_0_database_and_backfills() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history(id INTEGER PRIMARY KEY, ts TEXT NOT NULL, app TEXT, style TEXT, raw TEXT, cleaned TEXT,
                corrected TEXT, audio TEXT, secs REAL, asr_ms INTEGER, llm_ms INTEGER);
             CREATE TABLE vocab(term TEXT PRIMARY KEY);
             CREATE TABLE fixes(wrong TEXT PRIMARY KEY, right TEXT NOT NULL, hits INTEGER DEFAULT 0);
             CREATE TABLE meetings(id INTEGER PRIMARY KEY, ts TEXT NOT NULL, secs REAL, title TEXT, transcript TEXT, notes TEXT,
                my_notes TEXT DEFAULT '', chat TEXT DEFAULT '', parts TEXT DEFAULT '', people TEXT DEFAULT '', cal TEXT DEFAULT '',
                live INTEGER DEFAULT 0);",
        )
        .unwrap();
        let t1 = segs(&[("Them", "the invoice is late again")]);
        let t2 = segs(&[("You", "nothing about money")]);
        conn.execute(
            "INSERT INTO meetings(ts,secs,title,transcript,notes,people,cal) VALUES('2026-11-10T10:00:00+03:30',600,'Budget review',?1,'## Budget\n- cut by 10%','Sam | Alex','Weekly sync')",
            [&t1],
        )
        .unwrap();
        conn.execute("INSERT INTO meetings(ts,secs,title,transcript,notes) VALUES('2026-11-11T10:00:00+03:30',300,'Invoice process',?1,'')", [&t2]).unwrap();
        let store = Store::from_connection(conn).unwrap();
        assert!(find(&store, "invoice").is_empty(), "nothing indexed before the backfill");
        store.backfill_search();
        assert_eq!(store.kv_get("fts").as_deref(), Some(crate::search::SEARCH_VERSION));
        // The title outweighs a word that was only said.
        assert_eq!(find(&store, "invoice"), vec![2, 1]);
        assert_eq!(find(&store, "alex"), vec![1]);
        assert_eq!(find(&store, "weekly"), vec![1]);
        let list = store.meetings();
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|m| m.template.is_empty() && m.transcript.is_empty()));
        // A chosen template is kept, and a later meeting with the same subject finds it.
        store.set_meeting_template(1, "one_on_one");
        assert_eq!(store.meeting_template(1), "one_on_one");
        assert_eq!(store.meeting(1).unwrap().template, "one_on_one");
        assert_eq!(store.template_for_subject("Weekly sync", 3).as_deref(), Some("one_on_one"));
        assert_eq!(store.template_for_subject("Weekly sync", 1), None);
        assert_eq!(store.template_for_subject("", 3), None);
        // The ask thread is stored in kv.
        store.kv_set("ask_all", "[]");
        store.kv_set("ask_all", "[1]");
        assert_eq!(store.kv_get("ask_all").as_deref(), Some("[1]"));
        assert!(!store.fts_warned.load(Ordering::SeqCst));
    }

    #[test]
    fn a_broken_search_index_never_fails_open_or_a_save() {
        let conn = Connection::open_in_memory().unwrap();
        // A plain table under the index's name: the virtual table is never created, every index write fails.
        conn.execute_batch("CREATE TABLE meeting_fts(x);").unwrap();
        let store = Store::from_connection(conn).unwrap();
        let id = store.begin_meeting("2026-11-11T09:44:02+03:30");
        store.update_meeting_recording(id, 60.0, &segs(&[("Them", "the staging server is green")]), "- my line");
        store.set_meeting_live(id, false);
        store.set_meeting_notes(id, "Launch", "## Release\n- Thursday");
        store.update_my_notes(id, "- my line, edited");
        store.set_meeting_meta(id, "Sam", "Weekly sync");
        let m = store.meeting(id).unwrap();
        assert_eq!((m.title.as_str(), m.notes.as_str(), m.my_notes.as_str(), m.cal.as_str()), ("Launch", "## Release\n- Thursday", "- my line, edited", "Weekly sync"));
        store.backfill_search();
        assert!(find(&store, "staging").is_empty());
        store.compact_search();
        store.delete_meeting(id);
        assert!(store.meeting(id).is_none());
        assert!(store.fts_warned.load(Ordering::SeqCst));
        assert_eq!(store.kv_get("fts"), None);
    }

    #[test]
    fn replaces_whole_words_only() {
        assert_eq!(replace_words("cat category cat.", "cat", "dog"), ("dog category dog.".to_string(), 2));
        // Case-insensitive + preserves sentence-initial capitalization & brand casing.
        assert_eq!(replace_words("Cat and cat", "cat", "dog"), ("Dog and dog".to_string(), 2));
        assert_eq!(replace_words("use iphone with seda", "iphone", "iPhone"), ("use iPhone with seda".to_string(), 1));
    }

    #[test]
    fn self_learning_filters_poison_and_keeps_accents() {
        // Rejects stopwords & unrelated everyday rephrasing.
        assert!(diff_substitutions("I went to a store", "I went to the office").is_empty());
        assert!(diff_substitutions("Use AI for notes", "Use AI assistant for notes").is_empty());
        // Learns accented mishearings, compound technical names, and brand casing.
        assert_eq!(
            diff_substitutions("We run node js on post gress", "We run Node.js on Postgres"),
            vec![("node js".to_string(), "Node.js".to_string()), ("post gress".to_string(), "Postgres".to_string())]
        );
        assert_eq!(
            diff_substitutions("Write it in bison please", "Write it in Python please"),
            vec![("bison".to_string(), "Python".to_string())]
        );
        assert_eq!(
            diff_substitutions("open seda today", "open Seda today"),
            vec![("seda".to_string(), "Seda".to_string())]
        );
    }

    #[test]
    fn single_pass_fixes_longest_first_without_cascading() {
        let store = Store::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        store.add_fix("AI", "AI assistant");
        store.add_fix("node", "Node");
        store.add_fix("node js", "Node.js");
        assert_eq!(store.apply_fixes("We use NODE JS with ai."), "We use Node.js with AI assistant.");
        // Preview mode doesn't inflate hit counters.
        let before_hits = store.fixes().into_iter().find(|f| f.wrong == "AI").unwrap().hits;
        assert_eq!(before_hits, 1);
        assert_eq!(store.apply_fixes_preview("ai works"), "AI assistant works");
        let after_hits = store.fixes().into_iter().find(|f| f.wrong == "AI").unwrap().hits;
        assert_eq!(after_hits, 1);
    }

    #[test]
    fn cjk_meeting_search_works() {
        let store = Store::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let id = store.begin_meeting("2026-11-12T10:00:00+09:00");
        let t = segs(&[("Them", "明日の会議予算について確認しましょう")]);
        store.update_meeting_recording(id, 120.0, &t, "");
        store.set_meeting_live(id, false);
        store.set_meeting_notes(id, "予算会議", "## 決定事項\n- 来週リリース");
        assert_eq!(find(&store, "予算"), vec![id]);
        assert_eq!(find(&store, "会議"), vec![id]);
        assert_eq!(find(&store, "リリース"), vec![id]);
        let snip = crate::search::snippet("明日の会議予算について確認しましょう", &crate::search::terms("会議")).unwrap();
        assert_eq!(snip[1], "会議");
    }

    #[test]
    fn unfinished_meetings_finds_interrupted_summaries() {
        let store = Store::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        // 1. Still recording (live > 0): NOT in unfinished_meetings (handled by live_meetings)
        let live_id = store.begin_meeting("2026-12-01T17:00:00Z");
        // 2. Finished recording (live = 0) with blank title & notes: SHOULD be recovered
        let stuck_id = store.begin_meeting("2026-12-01T17:38:00Z");
        store.update_meeting_recording(stuck_id, 3120.0, &segs(&[("You", "Let's finalize the rollout.")]), "");
        store.set_meeting_notes(stuck_id, "", "");
        store.set_meeting_live(stuck_id, false);
        // 3. Completed meeting with title & notes: NOT unfinished
        let done_id = store.begin_meeting("2026-12-01T18:00:00Z");
        store.set_meeting_live(done_id, false);
        store.set_meeting_notes(done_id, "Done call", "Notes here.");

        assert_eq!(store.unfinished_meetings(), vec![stuck_id]);
        assert!(store.live_meetings().iter().any(|(id, _)| *id == live_id));

        // Once notes or fallback title are saved, it is no longer unfinished
        store.set_meeting_notes(stuck_id, "Meeting", "Notes skipped.");
        assert!(store.unfinished_meetings().is_empty());
    }

    #[test]
    fn multilingual_fixes_handle_chinese_spaceless_and_greek_tonos() {
        let fixes = vec![
            Fix { wrong: "赛达".into(), right: "Seda".into(), hits: 0 },
            Fix { wrong: "συνεδρίαση".into(), right: "Συνεδρίαση".into(), hits: 0 },
        ];
        let (zh_out, zh_counts) = apply_fixes_single_pass("我们明天用赛达开会", &fixes);
        assert_eq!(zh_out, "我们明天用Seda开会");
        assert_eq!(zh_counts, vec![("赛达".into(), 1)]);

        let (el_out, el_counts) = apply_fixes_single_pass("έχουμε συνεδριαση αύριο", &fixes);
        assert_eq!(el_out, "έχουμε Συνεδρίαση αύριο");
        assert_eq!(el_counts, vec![("συνεδρίαση".into(), 1)]);
    }

    #[test]
    fn diff_bounds_large_docs_and_checkbox_toggles_learn_nothing() {
        let store = Store::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let before = "## Next steps\n- [ ] **Send invoice** (Sam)\n- [x] **Call Bob** (Alex)";
        let after = "## Next steps\n- [x] **Send invoice** (Sam)\n- [ ] **Call Bob** (Alex)";
        assert!(store.learn_from_meeting_edit(before, after).is_empty());

        let big_a = (0..1000).map(|i| format!("alpha{i}")).collect::<Vec<_>>().join(" ");
        let big_b = (0..1000).map(|i| format!("beta{i}")).collect::<Vec<_>>().join(" ");
        assert!(diff_substitutions(&big_a, &big_b).is_empty());
    }

    #[test]
    fn split_meeting_atomic_keeps_unfinished_and_counts_siblings() {
        let store = Store::from_connection(Connection::open_in_memory().unwrap()).unwrap();
        let ts = "2026-12-01T10:00:00Z";
        let id = store.try_begin_meeting(ts).unwrap();
        store.set_meeting_live(id, false);
        let groups = vec![
            ("Vendor call".to_string(), 120.0, segs(&[("Sam", "Quote looks good")])),
            ("Printer ticket".to_string(), 90.0, segs(&[("Bob", "Restarted spooler")])),
        ];
        let ids = store.split_meeting_atomic(id, ts, "- my note", "ticket", &groups).unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], id);
        assert_eq!(store.sibling_count_for_ts(ts, ids[0]), 1);
        // Both split rows keep empty `title` (hint goes into `cal`) so interrupted note writing recovers.
        let unfinished = store.unfinished_meetings();
        assert!(unfinished.contains(&ids[0]) && unfinished.contains(&ids[1]), "unfinished={unfinished:?}");
        assert_eq!(store.meeting(ids[1]).unwrap().cal, "Printer ticket");
        assert!(store.meeting(ids[1]).unwrap().title.is_empty());
        store.delete_meeting(ids[1]);
        assert_eq!(store.sibling_count_for_ts(ts, ids[0]), 0);
    }
}
