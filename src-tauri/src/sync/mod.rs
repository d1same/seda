//! Bidirectional cross-device sync engine for Seda (meetings, vocabulary, learned fixes, and
//! custom note templates) over any `SyncTransport` (OneDrive AppFolder today).
pub mod auth;
pub mod crypto;
pub mod transport;

use crate::store::{Store, SyncMeetingRow, now_utc_ms};
use crate::templates::Template;
use crypto::{
    EnvelopeError, VaultManifest, create_encrypted_vault, open_envelope, plain_vault, seal_envelope, sha256_hex,
    unlock_vault, verify_cached_key,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use transport::{SyncTransport, TransportError};
use zeroize::Zeroizing;

pub const BUILTIN_CLIENT_ID: Option<&str> = option_env!("SEDA_ONEDRIVE_CLIENT_ID");
const TOMBSTONE_TTL_MS: i64 = 90 * 24 * 60 * 60 * 1000;
const VAULT_PATH: &str = "vault.json";
const VOCAB_PATH: &str = "meta/vocab.json";
const FIXES_PATH: &str = "meta/fixes.json";
const TEMPLATES_PATH: &str = "meta/templates.json";
const TEMPLATE_TS_KV: &str = "sync_template_ts";

/// Resolve the effective Entra ID Public Client ID (custom setting wins over compile-time default).
pub fn effective_client_id(custom: &str) -> Option<String> {
    let trimmed = custom.trim();
    if !trimmed.is_empty() {
        return Some(trimmed.to_string());
    }
    BUILTIN_CLIENT_ID.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct SyncStatus {
    /// "disconnected" | "connecting" | "idle" | "syncing" | "needs_passphrase" | "auth_expired" | "error"
    pub state: String,
    pub connected: bool,
    pub enabled: bool,
    pub encrypted: bool,
    pub unlocked: bool,
    pub account_name: String,
    pub account_email: String,
    pub last_sync_ms: i64,
    pub error: String,
    pub has_builtin_client_id: bool,
    pub client_id_configured: bool,
}

#[derive(Debug)]
pub enum SyncError {
    NeedsPassphrase,
    AuthExpired,
    Failed(String),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsPassphrase => write!(f, "Enter your sync passphrase to unlock encrypted notes."),
            Self::AuthExpired => write!(f, "OneDrive sign-in expired — please sign in again."),
            Self::Failed(s) => write!(f, "{s}"),
        }
    }
}

impl From<TransportError> for SyncError {
    fn from(e: TransportError) -> Self {
        match e {
            TransportError::Unauthorized => Self::AuthExpired,
            other => Self::Failed(other.to_string()),
        }
    }
}

impl From<EnvelopeError> for SyncError {
    fn from(e: EnvelopeError) -> Self {
        match e {
            EnvelopeError::PassphraseRequired | EnvelopeError::DecryptFailed => Self::NeedsPassphrase,
            EnvelopeError::InvalidFormat(s) => Self::Failed(s),
        }
    }
}

#[derive(Debug, Default)]
pub struct SyncReport {
    pub pulled: usize,
    pub pushed: usize,
    pub deleted: usize,
    pub conflicts: usize,
    pub vault_encrypted: bool,
    pub changed_meetings: bool,
    pub changed_vocab: bool,
    pub changed_fixes: bool,
    pub merged_templates: Option<Vec<Template>>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct MeetingDoc {
    sync_id: String,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    ts: String,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    secs: f64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    transcript: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    my_notes: String,
    #[serde(default)]
    chat: String,
    #[serde(default)]
    people: String,
    #[serde(default)]
    cal: String,
    #[serde(default)]
    template: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct VocabEntry {
    updated_at: i64,
    #[serde(default)]
    deleted: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct FixEntry {
    #[serde(default)]
    right: String,
    #[serde(default)]
    hits: i64,
    updated_at: i64,
    #[serde(default)]
    deleted: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct TemplateEntry {
    #[serde(default)]
    template: Option<Template>,
    updated_at: i64,
    #[serde(default)]
    deleted: bool,
}

fn meeting_doc_from_row(r: &SyncMeetingRow) -> MeetingDoc {
    MeetingDoc {
        sync_id: r.sync_id.clone(),
        deleted: false,
        ts: r.ts.clone(),
        created_at: r.created_at,
        updated_at: r.updated_at,
        secs: r.secs,
        title: r.title.clone(),
        transcript: r.transcript.clone(),
        notes: r.notes.clone(),
        my_notes: r.my_notes.clone(),
        chat: r.chat.clone(),
        people: r.people.clone(),
        cal: r.cal.clone(),
        template: r.template.clone(),
    }
}

fn row_from_meeting_doc(d: &MeetingDoc) -> SyncMeetingRow {
    SyncMeetingRow {
        id: 0,
        sync_id: d.sync_id.clone(),
        ts: d.ts.clone(),
        created_at: d.created_at,
        updated_at: d.updated_at,
        secs: d.secs,
        title: d.title.clone(),
        transcript: d.transcript.clone(),
        notes: d.notes.clone(),
        my_notes: d.my_notes.clone(),
        chat: d.chat.clone(),
        people: d.people.clone(),
        cal: d.cal.clone(),
        template: d.template.clone(),
    }
}

/// Stable content hash of a meeting's meaningful fields (excluding timestamps/local ID).
fn meeting_content_hash(d: &MeetingDoc) -> String {
    if d.deleted {
        return format!("tombstone:{}", d.updated_at);
    }
    let canonical = serde_json::json!([
        &d.ts,
        d.secs.to_bits(),
        &d.title,
        &d.transcript,
        &d.notes,
        &d.my_notes,
        &d.chat,
        &d.people,
        &d.cal,
        &d.template,
    ]);
    sha256_hex(canonical.to_string().as_bytes())
}

/// Record timestamp/tombstone updates whenever the user edits custom templates in Settings.
pub fn track_template_changes(store: &Store, before: &[Template], after: &[Template]) {
    let mut ts_map: HashMap<String, i64> = store
        .kv_get(TEMPLATE_TS_KV)
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
    let now = now_utc_ms();
    let old_map: HashMap<&str, &Template> = before.iter().map(|t| (t.id.as_str(), t)).collect();
    let new_map: HashMap<&str, &Template> = after.iter().map(|t| (t.id.as_str(), t)).collect();
    for (id, tpl) in &new_map {
        if old_map.get(id).copied() != Some(*tpl) {
            ts_map.insert((*id).to_string(), now);
            store.sync_clear_tombstone("template", id);
        }
    }
    for id in old_map.keys() {
        if !new_map.contains_key(id) {
            ts_map.remove(*id);
            store.sync_record_tombstone("template", id, now);
        }
    }
    if let Ok(j) = serde_json::to_string(&ts_map) {
        store.kv_set(TEMPLATE_TS_KV, &j);
    }
}

pub fn load_or_init_vault(transport: &dyn SyncTransport) -> Result<VaultManifest, SyncError> {
    match transport.get_file(VAULT_PATH) {
        Ok(f) => serde_json::from_slice(&f.bytes).map_err(|e| SyncError::Failed(format!("Corrupt vault.json: {e}"))),
        Err(TransportError::NotFound) => {
            let v = plain_vault(now_utc_ms());
            let bytes = serde_json::to_vec_pretty(&v).map_err(|e| SyncError::Failed(e.to_string()))?;
            transport.put_file(VAULT_PATH, &bytes)?;
            Ok(v)
        }
        Err(e) => Err(e.into()),
    }
}

/// Try non-overlapping merge of two concurrently edited versions of the same meeting.
/// Returns `Some(merged)` if one side only changed `my_notes` while the other changed `notes`/`title`
/// (or one side added missing text to an empty field); otherwise `None` (caller creates a safe conflict copy).
fn try_clean_merge(local: &MeetingDoc, remote: &MeetingDoc) -> Option<MeetingDoc> {
    let notes_same = local.notes == remote.notes && local.title == remote.title;
    let mine_same = local.my_notes == remote.my_notes;
    let transcript_same = local.transcript == remote.transcript;
    if !transcript_same && !local.transcript.is_empty() && !remote.transcript.is_empty() {
        return None;
    }
    if notes_same || mine_same || local.my_notes.trim().is_empty() || remote.my_notes.trim().is_empty() {
        let primary = if local.updated_at >= remote.updated_at { local } else { remote };
        let other = if local.updated_at >= remote.updated_at { remote } else { local };
        let mut merged = primary.clone();
        if merged.my_notes.trim().is_empty() && !other.my_notes.trim().is_empty() {
            merged.my_notes = other.my_notes.clone();
        } else if !mine_same && notes_same {
            merged.my_notes = primary.my_notes.clone();
        } else if !notes_same && mine_same {
            merged.notes = primary.notes.clone();
            merged.title = primary.title.clone();
        } else if !notes_same && !mine_same {
            // One side's my_notes was empty, already handled above; both non-empty & both changed -> conflict!
            return None;
        }
        if merged.transcript.len() < other.transcript.len() {
            merged.transcript = other.transcript.clone();
            merged.secs = merged.secs.max(other.secs);
        }
        merged.updated_at = now_utc_ms().max(local.updated_at).max(remote.updated_at) + 1;
        return Some(merged);
    }
    None
}

fn meeting_path(sync_id: &str) -> String {
    format!("meetings/{sync_id}.json")
}

/// Run a full incremental bidirectional sync cycle over `transport`.
pub fn run_sync_with_transport(
    store: &Store,
    local_templates: &[Template],
    transport: &dyn SyncTransport,
    vault_key: Option<&[u8; 32]>,
) -> Result<SyncReport, SyncError> {
    let vault = load_or_init_vault(transport)?;
    let (active_key, active_salt) = if vault.encrypted {
        let Some(k) = vault_key else {
            return Err(SyncError::NeedsPassphrase);
        };
        if !verify_cached_key(&vault, k) {
            return Err(SyncError::NeedsPassphrase);
        }
        (Some(k), vault.salt.as_deref())
    } else {
        (None, None)
    };

    let mut report = SyncReport { vault_encrypted: vault.encrypted, ..Default::default() };

    // 1. Sync meetings
    sync_meetings(store, transport, active_key, active_salt, &mut report)?;

    // 2. Sync vocabulary
    sync_vocab(store, transport, active_key, active_salt, &mut report)?;

    // 3. Sync learned fixes
    sync_fixes(store, transport, active_key, active_salt, &mut report)?;

    // 4. Sync custom templates
    sync_templates(store, local_templates, transport, active_key, active_salt, &mut report)?;

    // 5. Prune expired local tombstones (>90 days)
    store.sync_prune_old_tombstones(now_utc_ms() - TOMBSTONE_TTL_MS);

    Ok(report)
}

fn sync_meetings(
    store: &Store,
    transport: &dyn SyncTransport,
    key: Option<&[u8; 32]>,
    salt: Option<&str>,
    report: &mut SyncReport,
) -> Result<(), SyncError> {
    let remote_list = transport.list_folder("meetings")?;
    let mut remote_by_id: HashMap<String, transport::RemoteItem> = HashMap::new();
    for item in remote_list {
        if let Some(sid) = item.name.strip_suffix(".json") {
            if !sid.is_empty() {
                remote_by_id.insert(sid.to_string(), item);
            }
        }
    }

    let local_rows: HashMap<String, SyncMeetingRow> = store
        .sync_finished_meetings()
        .into_iter()
        .map(|r| (r.sync_id.clone(), r))
        .collect();
    let local_tombs = store.sync_tombstones("meeting");
    let state_map = store.sync_state_map("meeting");

    let mut all_ids: HashSet<String> = HashSet::new();
    all_ids.extend(local_rows.keys().cloned());
    all_ids.extend(local_tombs.keys().cloned());
    all_ids.extend(remote_by_id.keys().cloned());

    let mut sorted_ids: Vec<String> = all_ids.into_iter().collect();
    sorted_ids.sort();

    for sid in sorted_ids {
        let path = meeting_path(&sid);
        let local_row = local_rows.get(&sid);
        let local_tomb = local_tombs.get(&sid).copied();
        let remote_item = remote_by_id.get(&sid);
        let saved = state_map.get(&sid);

        let local_doc = local_row.map(meeting_doc_from_row);
        let local_hash = if let Some(ref d) = local_doc {
            meeting_content_hash(d)
        } else if let Some(ts) = local_tomb {
            format!("tombstone:{ts}")
        } else {
            String::new()
        };

        let remote_changed = match (remote_item, saved) {
            (Some(ri), Some(st)) => ri.etag.is_empty() || ri.etag != st.remote_etag,
            (Some(_), None) => true,
            (None, _) => false,
        };
        let local_changed = match saved {
            Some(st) => local_hash != st.content_hash,
            None => local_doc.is_some() || local_tomb.is_some(),
        };

        if !remote_changed && !local_changed {
            continue;
        }

        // Case 1: Only local exists (or local changed and remote did not)
        if remote_item.is_none() || (local_changed && !remote_changed) {
            if let Some(ref doc) = local_doc {
                let bytes = seal_envelope(&path, doc, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
                let etag = transport.put_file(&path, &bytes)?;
                store.sync_state_upsert("meeting", &sid, &etag, now_utc_ms(), &local_hash);
                report.pushed += 1;
            } else if let Some(del_at) = local_tomb {
                // Only upload a tombstone if the meeting existed remotely (or was previously synced).
                if remote_item.is_some() || saved.is_some() {
                    let tomb = MeetingDoc {
                        sync_id: sid.clone(),
                        deleted: true,
                        updated_at: del_at,
                        ts: String::new(),
                        created_at: 0,
                        secs: 0.0,
                        title: String::new(),
                        transcript: String::new(),
                        notes: String::new(),
                        my_notes: String::new(),
                        chat: String::new(),
                        people: String::new(),
                        cal: String::new(),
                        template: String::new(),
                    };
                    let bytes = seal_envelope(&path, &tomb, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
                    let etag = transport.put_file(&path, &bytes)?;
                    store.sync_state_upsert("meeting", &sid, &etag, now_utc_ms(), &local_hash);
                    report.pushed += 1;
                }
            }
            continue;
        }

        // Remote exists and changed (or never synced locally) — fetch & decrypt it.
        let remote_file = match transport.get_file(&path) {
            Ok(f) => f,
            Err(TransportError::NotFound) => continue,
            Err(e) => return Err(e.into()),
        };
        let remote_doc: MeetingDoc = open_envelope(&path, &remote_file.bytes, key)?;
        let remote_hash = meeting_content_hash(&remote_doc);

        if remote_doc.deleted {
            if let Some(ref ldoc) = local_doc {
                if ldoc.updated_at > remote_doc.updated_at {
                    // Local was edited after remote deleted -> local edit wins.
                    let bytes = seal_envelope(&path, ldoc, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
                    let etag = transport.put_file(&path, &bytes)?;
                    store.sync_state_upsert("meeting", &sid, &etag, now_utc_ms(), &local_hash);
                    report.pushed += 1;
                } else {
                    if store.sync_delete_meeting_by_sync_id(&sid, remote_doc.updated_at) {
                        report.deleted += 1;
                        report.changed_meetings = true;
                    }
                    store.sync_state_upsert("meeting", &sid, &remote_file.etag, now_utc_ms(), &remote_hash);
                }
            } else {
                store.sync_record_tombstone("meeting", &sid, remote_doc.updated_at);
                store.sync_state_upsert("meeting", &sid, &remote_file.etag, now_utc_ms(), &remote_hash);
            }
            continue;
        }

        // Remote is an active meeting.
        if let Some(del_at) = local_tomb {
            if local_doc.is_none() && del_at >= remote_doc.updated_at {
                // Local deleted this meeting after remote's last edit -> overwrite remote with tombstone.
                let tomb = MeetingDoc {
                    sync_id: sid.clone(),
                    deleted: true,
                    updated_at: del_at,
                    ts: String::new(),
                    created_at: 0,
                    secs: 0.0,
                    title: String::new(),
                    transcript: String::new(),
                    notes: String::new(),
                    my_notes: String::new(),
                    chat: String::new(),
                    people: String::new(),
                    cal: String::new(),
                    template: String::new(),
                };
                let bytes = seal_envelope(&path, &tomb, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
                let etag = transport.put_file(&path, &bytes)?;
                store.sync_state_upsert("meeting", &sid, &etag, now_utc_ms(), &local_hash);
                report.pushed += 1;
                continue;
            }
        }

        let Some(ref ldoc) = local_doc else {
            // New meeting from another device -> insert locally.
            if store.sync_upsert_meeting(&row_from_meeting_doc(&remote_doc)).map_err(|e| SyncError::Failed(e.to_string()))?.is_some() {
                store.sync_state_upsert("meeting", &sid, &remote_file.etag, now_utc_ms(), &remote_hash);
                report.pulled += 1;
                report.changed_meetings = true;
            }
            continue;
        };

        if local_hash == remote_hash {
            // Already identical content across devices.
            store.sync_state_upsert("meeting", &sid, &remote_file.etag, now_utc_ms(), &local_hash);
            continue;
        }

        if !local_changed {
            // Only remote changed -> apply cleanly.
            if store.sync_upsert_meeting(&row_from_meeting_doc(&remote_doc)).map_err(|e| SyncError::Failed(e.to_string()))?.is_some() {
                store.sync_state_upsert("meeting", &sid, &remote_file.etag, now_utc_ms(), &remote_hash);
                report.pulled += 1;
                report.changed_meetings = true;
            }
            continue;
        }

        // Both local and remote changed concurrently -> try clean non-overlapping merge first.
        if let Some(merged) = try_clean_merge(ldoc, &remote_doc) {
            let mhash = meeting_content_hash(&merged);
            let _ = store.sync_upsert_meeting(&row_from_meeting_doc(&merged));
            let bytes = seal_envelope(&path, &merged, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
            let etag = transport.put_file(&path, &bytes)?;
            store.sync_state_upsert("meeting", &sid, &etag, now_utc_ms(), &mhash);
            report.pushed += 1;
            report.changed_meetings = true;
        } else {
            // Genuine concurrent conflict on the same text fields: newer edit stays on `sync_id`,
            // losing edit is preserved as a separate "(Conflict copy)" meeting so nothing is lost.
            let (winner, loser) = if ldoc.updated_at >= remote_doc.updated_at {
                (ldoc.clone(), remote_doc.clone())
            } else {
                (remote_doc.clone(), ldoc.clone())
            };
            let mut copy = row_from_meeting_doc(&loser);
            let base = if copy.title.trim().is_empty() { "Meeting" } else { copy.title.trim() };
            copy.title = format!("{base} (Conflict copy)");
            if let Ok((_, copy_sid)) = store.sync_insert_conflict_copy(&copy) {
                copy.sync_id = copy_sid.clone();
                let copy_doc = meeting_doc_from_row(&copy);
                let copy_path = meeting_path(&copy_sid);
                let copy_bytes = seal_envelope(&copy_path, &copy_doc, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
                if let Ok(cetag) = transport.put_file(&copy_path, &copy_bytes) {
                    store.sync_state_upsert("meeting", &copy_sid, &cetag, now_utc_ms(), &meeting_content_hash(&copy_doc));
                }
            }
            let whash = meeting_content_hash(&winner);
            let _ = store.sync_upsert_meeting(&row_from_meeting_doc(&winner));
            let wbytes = seal_envelope(&path, &winner, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
            let wetag = transport.put_file(&path, &wbytes)?;
            store.sync_state_upsert("meeting", &sid, &wetag, now_utc_ms(), &whash);
            report.conflicts += 1;
            report.pushed += 1;
            report.changed_meetings = true;
        }
    }

    Ok(())
}

fn sync_vocab(
    store: &Store,
    transport: &dyn SyncTransport,
    key: Option<&[u8; 32]>,
    salt: Option<&str>,
    report: &mut SyncReport,
) -> Result<(), SyncError> {
    let mut local_map: BTreeMap<String, VocabEntry> = BTreeMap::new();
    for v in store.sync_vocab_all() {
        local_map.insert(v.term, VocabEntry { updated_at: v.updated_at, deleted: false });
    }
    for (k, del_at) in store.sync_tombstones("vocab") {
        let replace = local_map.get(&k).is_none_or(|e| del_at >= e.updated_at);
        if replace {
            local_map.insert(k, VocabEntry { updated_at: del_at, deleted: true });
        }
    }

    let remote_opt = match transport.get_file(VOCAB_PATH) {
        Ok(f) => Some((f.etag, open_envelope::<BTreeMap<String, VocabEntry>>(VOCAB_PATH, &f.bytes, key)?)),
        Err(TransportError::NotFound) => None,
        Err(e) => return Err(e.into()),
    };

    let (remote_etag, remote_map) = remote_opt.unwrap_or_else(|| (String::new(), BTreeMap::new()));
    let mut merged = remote_map.clone();
    for (term, le) in &local_map {
        match merged.get(term) {
            Some(re) if re.updated_at > le.updated_at => {}
            Some(re) if re.updated_at == le.updated_at && re.deleted == le.deleted => {}
            _ => {
                merged.insert(term.clone(), le.clone());
            }
        }
    }

    for (term, me) in &merged {
        let local_e = local_map.get(term);
        if local_e != Some(me) {
            if me.deleted {
                store.sync_delete_vocab(term, me.updated_at);
            } else {
                store.sync_upsert_vocab(term, me.updated_at);
            }
            report.changed_vocab = true;
            report.pulled += 1;
        }
    }

    if merged != remote_map || (remote_etag.is_empty() && !merged.is_empty()) {
        let bytes = seal_envelope(VOCAB_PATH, &merged, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
        let etag = transport.put_file(VOCAB_PATH, &bytes)?;
        store.sync_state_upsert("meta", "vocab", &etag, now_utc_ms(), &sha256_hex(&bytes));
        report.pushed += 1;
    }
    Ok(())
}

fn sync_fixes(
    store: &Store,
    transport: &dyn SyncTransport,
    key: Option<&[u8; 32]>,
    salt: Option<&str>,
    report: &mut SyncReport,
) -> Result<(), SyncError> {
    let mut local_map: BTreeMap<String, FixEntry> = BTreeMap::new();
    for f in store.sync_fixes_all() {
        local_map.insert(f.wrong, FixEntry { right: f.right, hits: f.hits, updated_at: f.updated_at, deleted: false });
    }
    for (k, del_at) in store.sync_tombstones("fix") {
        let replace = local_map.get(&k).is_none_or(|e| del_at >= e.updated_at);
        if replace {
            local_map.insert(k, FixEntry { right: String::new(), hits: 0, updated_at: del_at, deleted: true });
        }
    }

    let remote_opt = match transport.get_file(FIXES_PATH) {
        Ok(f) => Some((f.etag, open_envelope::<BTreeMap<String, FixEntry>>(FIXES_PATH, &f.bytes, key)?)),
        Err(TransportError::NotFound) => None,
        Err(e) => return Err(e.into()),
    };

    let (remote_etag, remote_map) = remote_opt.unwrap_or_else(|| (String::new(), BTreeMap::new()));
    let mut merged = remote_map.clone();
    for (wrong, le) in &local_map {
        match merged.get(wrong) {
            Some(re) if re.updated_at > le.updated_at => {
                if !re.deleted && !le.deleted && le.hits > re.hits {
                    let mut upd = re.clone();
                    upd.hits = le.hits;
                    merged.insert(wrong.clone(), upd);
                }
            }
            Some(re) => {
                let mut upd = le.clone();
                if !re.deleted && !le.deleted {
                    upd.hits = upd.hits.max(re.hits);
                }
                merged.insert(wrong.clone(), upd);
            }
            None => {
                merged.insert(wrong.clone(), le.clone());
            }
        }
    }

    for (wrong, me) in &merged {
        let local_e = local_map.get(wrong);
        if local_e != Some(me) {
            if me.deleted {
                store.sync_delete_fix(wrong, me.updated_at);
            } else {
                store.sync_upsert_fix(wrong, &me.right, me.hits, me.updated_at);
            }
            report.changed_fixes = true;
            report.pulled += 1;
        }
    }

    if merged != remote_map || (remote_etag.is_empty() && !merged.is_empty()) {
        let bytes = seal_envelope(FIXES_PATH, &merged, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
        let etag = transport.put_file(FIXES_PATH, &bytes)?;
        store.sync_state_upsert("meta", "fixes", &etag, now_utc_ms(), &sha256_hex(&bytes));
        report.pushed += 1;
    }
    Ok(())
}

fn sync_templates(
    store: &Store,
    local_templates: &[Template],
    transport: &dyn SyncTransport,
    key: Option<&[u8; 32]>,
    salt: Option<&str>,
    report: &mut SyncReport,
) -> Result<(), SyncError> {
    let mut ts_map: HashMap<String, i64> = store
        .kv_get(TEMPLATE_TS_KV)
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
    let now = now_utc_ms();
    let mut local_map: BTreeMap<String, TemplateEntry> = BTreeMap::new();
    for t in local_templates {
        let ts = *ts_map.entry(t.id.clone()).or_insert(now);
        local_map.insert(t.id.clone(), TemplateEntry { template: Some(t.clone()), updated_at: ts, deleted: false });
    }
    for (id, del_at) in store.sync_tombstones("template") {
        let replace = local_map.get(&id).is_none_or(|e| del_at >= e.updated_at);
        if replace {
            local_map.insert(id, TemplateEntry { template: None, updated_at: del_at, deleted: true });
        }
    }

    let remote_opt = match transport.get_file(TEMPLATES_PATH) {
        Ok(f) => Some((f.etag, open_envelope::<BTreeMap<String, TemplateEntry>>(TEMPLATES_PATH, &f.bytes, key)?)),
        Err(TransportError::NotFound) => None,
        Err(e) => return Err(e.into()),
    };
    let (remote_etag, remote_map) = remote_opt.unwrap_or_else(|| (String::new(), BTreeMap::new()));
    let mut merged = remote_map.clone();
    for (id, le) in &local_map {
        match merged.get(id) {
            Some(re) if re.updated_at > le.updated_at => {}
            _ => {
                merged.insert(id.clone(), le.clone());
            }
        }
    }

    let mut next_templates = Vec::new();
    let mut next_ts_map = HashMap::new();
    for (id, me) in &merged {
        if me.deleted {
            store.sync_record_tombstone("template", id, me.updated_at);
        } else if let Some(ref tpl) = me.template {
            next_templates.push(tpl.clone());
            next_ts_map.insert(id.clone(), me.updated_at);
            store.sync_clear_tombstone("template", id);
        }
    }
    let cleaned = crate::templates::clean(next_templates);
    if cleaned != local_templates {
        report.merged_templates = Some(cleaned);
        report.pulled += 1;
    }
    if let Ok(j) = serde_json::to_string(&next_ts_map) {
        store.kv_set(TEMPLATE_TS_KV, &j);
    }

    if merged != remote_map || (remote_etag.is_empty() && !merged.is_empty()) {
        let bytes = seal_envelope(TEMPLATES_PATH, &merged, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
        let etag = transport.put_file(TEMPLATES_PATH, &bytes)?;
        store.sync_state_upsert("meta", "templates", &etag, now_utc_ms(), &sha256_hex(&bytes));
        report.pushed += 1;
    }
    Ok(())
}

/// Enable or rotate end-to-end encryption on the remote vault and re-upload all synced records.
pub fn enable_vault_encryption(
    store: &Store,
    local_templates: &[Template],
    transport: &dyn SyncTransport,
    passphrase: &str,
) -> Result<(VaultManifest, Zeroizing<[u8; 32]>), SyncError> {
    let (manifest, key) = create_encrypted_vault(passphrase, now_utc_ms()).map_err(|e| SyncError::Failed(e.to_string()))?;
    let vbytes = serde_json::to_vec_pretty(&manifest).map_err(|e| SyncError::Failed(e.to_string()))?;
    transport.put_file(VAULT_PATH, &vbytes)?;
    reupload_all_records(store, local_templates, transport, Some(&key), manifest.salt.as_deref())?;
    Ok((manifest, key))
}

/// Disable end-to-end encryption on the remote vault and re-upload all synced records in plaintext JSON.
pub fn disable_vault_encryption(
    store: &Store,
    local_templates: &[Template],
    transport: &dyn SyncTransport,
) -> Result<(), SyncError> {
    let manifest = plain_vault(now_utc_ms());
    let vbytes = serde_json::to_vec_pretty(&manifest).map_err(|e| SyncError::Failed(e.to_string()))?;
    transport.put_file(VAULT_PATH, &vbytes)?;
    reupload_all_records(store, local_templates, transport, None, None)?;
    Ok(())
}

/// Unlock an already-encrypted remote vault on a new device using `passphrase`.
pub fn unlock_remote_vault(
    transport: &dyn SyncTransport,
    passphrase: &str,
) -> Result<(VaultManifest, Zeroizing<[u8; 32]>), SyncError> {
    let vault = load_or_init_vault(transport)?;
    let key = unlock_vault(&vault, passphrase).map_err(|e| SyncError::Failed(e.to_string()))?;
    Ok((vault, key))
}

fn reupload_all_records(
    store: &Store,
    local_templates: &[Template],
    transport: &dyn SyncTransport,
    key: Option<&[u8; 32]>,
    salt: Option<&str>,
) -> Result<(), SyncError> {
    store.sync_state_clear_all();
    let live_meetings = store.sync_finished_meetings();
    let mut live_ids: HashSet<String> = HashSet::new();
    for row in &live_meetings {
        live_ids.insert(row.sync_id.clone());
        let doc = meeting_doc_from_row(row);
        let path = meeting_path(&row.sync_id);
        let bytes = seal_envelope(&path, &doc, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
        let etag = transport.put_file(&path, &bytes)?;
        store.sync_state_upsert("meeting", &row.sync_id, &etag, now_utc_ms(), &meeting_content_hash(&doc));
    }
    // Re-seal meeting tombstones (and any leftover remote meeting files not in live_ids) under the new vault key
    // so no stale-key file remains on OneDrive after enabling/rotating/disabling encryption.
    let mut tombs = store.sync_tombstones("meeting");
    if let Ok(remote_list) = transport.list_folder("meetings") {
        let now = now_utc_ms();
        for item in remote_list {
            if let Some(sid) = item.name.strip_suffix(".json") {
                if !sid.is_empty() && !live_ids.contains(sid) {
                    tombs.entry(sid.to_string()).or_insert(now);
                }
            }
        }
    }
    for (sid, del_at) in tombs {
        if live_ids.contains(&sid) {
            continue;
        }
        let path = meeting_path(&sid);
        let tomb = MeetingDoc {
            sync_id: sid.clone(),
            deleted: true,
            updated_at: del_at,
            ts: String::new(),
            created_at: 0,
            secs: 0.0,
            title: String::new(),
            transcript: String::new(),
            notes: String::new(),
            my_notes: String::new(),
            chat: String::new(),
            people: String::new(),
            cal: String::new(),
            template: String::new(),
        };
        let bytes = seal_envelope(&path, &tomb, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
        let etag = transport.put_file(&path, &bytes)?;
        store.sync_state_upsert("meeting", &sid, &etag, now_utc_ms(), &format!("tombstone:{del_at}"));
    }

    let mut vocab: BTreeMap<String, VocabEntry> = BTreeMap::new();
    for v in store.sync_vocab_all() {
        vocab.insert(v.term, VocabEntry { updated_at: v.updated_at, deleted: false });
    }
    for (term, del_at) in store.sync_tombstones("vocab") {
        if vocab.get(&term).is_none_or(|e| del_at >= e.updated_at) {
            vocab.insert(term, VocabEntry { updated_at: del_at, deleted: true });
        }
    }
    let vbytes = seal_envelope(VOCAB_PATH, &vocab, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
    let vetag = transport.put_file(VOCAB_PATH, &vbytes)?;
    store.sync_state_upsert("meta", "vocab", &vetag, now_utc_ms(), &sha256_hex(&vbytes));

    let mut fixes: BTreeMap<String, FixEntry> = BTreeMap::new();
    for f in store.sync_fixes_all() {
        fixes.insert(f.wrong, FixEntry { right: f.right, hits: f.hits, updated_at: f.updated_at, deleted: false });
    }
    for (wrong, del_at) in store.sync_tombstones("fix") {
        if fixes.get(&wrong).is_none_or(|e| del_at >= e.updated_at) {
            fixes.insert(wrong, FixEntry { right: String::new(), hits: 0, updated_at: del_at, deleted: true });
        }
    }
    let fbytes = seal_envelope(FIXES_PATH, &fixes, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
    let fetag = transport.put_file(FIXES_PATH, &fbytes)?;
    store.sync_state_upsert("meta", "fixes", &fetag, now_utc_ms(), &sha256_hex(&fbytes));

    let now = now_utc_ms();
    let ts_map: HashMap<String, i64> = store
        .kv_get(TEMPLATE_TS_KV)
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
    let mut tpls: BTreeMap<String, TemplateEntry> = BTreeMap::new();
    for t in local_templates {
        let ts = ts_map.get(&t.id).copied().unwrap_or(now);
        tpls.insert(t.id.clone(), TemplateEntry { template: Some(t.clone()), updated_at: ts, deleted: false });
    }
    for (id, del_at) in store.sync_tombstones("template") {
        if tpls.get(&id).is_none_or(|e| del_at >= e.updated_at) {
            tpls.insert(id, TemplateEntry { template: None, updated_at: del_at, deleted: true });
        }
    }
    let tbytes = seal_envelope(TEMPLATES_PATH, &tpls, key, salt).map_err(|e| SyncError::Failed(e.to_string()))?;
    let tetag = transport.put_file(TEMPLATES_PATH, &tbytes)?;
    store.sync_state_upsert("meta", "templates", &tetag, now_utc_ms(), &sha256_hex(&tbytes));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use rusqlite::Connection;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[derive(Default)]
    struct MockCloud {
        files: Mutex<HashMap<String, (String, Vec<u8>)>>,
        seq: AtomicU64,
    }

    impl SyncTransport for MockCloud {
        fn get_file(&self, path: &str) -> Result<transport::RemoteFile, TransportError> {
            self.files
                .lock()
                .get(path)
                .map(|(etag, bytes)| transport::RemoteFile { etag: etag.clone(), bytes: bytes.clone() })
                .ok_or(TransportError::NotFound)
        }
        fn put_file(&self, path: &str, bytes: &[u8]) -> Result<String, TransportError> {
            let etag = format!("etag-{}", self.seq.fetch_add(1, Ordering::Relaxed) + 1);
            self.files.lock().insert(path.to_string(), (etag.clone(), bytes.to_vec()));
            Ok(etag)
        }
        fn list_folder(&self, folder: &str) -> Result<Vec<transport::RemoteItem>, TransportError> {
            let prefix = format!("{}/", folder.trim_matches('/'));
            let files = self.files.lock();
            Ok(files
                .iter()
                .filter_map(|(k, (etag, bytes))| {
                    let name = k.strip_prefix(&prefix)?;
                    if name.contains('/') { return None; }
                    Some(transport::RemoteItem { name: name.to_string(), etag: etag.clone(), size: bytes.len() as u64 })
                })
                .collect())
        }
    }

    fn mem_store() -> Store {
        Store::from_connection(Connection::open_in_memory().unwrap()).unwrap()
    }

    #[test]
    fn two_devices_sync_meetings_vocab_fixes_templates_and_deletes() {
        let cloud = MockCloud::default();
        let dev_a = mem_store();
        let dev_b = mem_store();

        // Device A creates a meeting, vocab, learned fix, and custom template.
        let id_a = dev_a.try_begin_meeting("2026-12-10T10:00:00Z").unwrap();
        dev_a.update_meeting_recording(id_a, 120.0, r#"[{"who":"You","start":1.0,"text":"Ship Friday"}]"#, "my bullet");
        dev_a.set_meeting_notes(id_a, "Launch Sync", "## Decisions\n- Ship Friday");
        dev_a.set_meeting_live(id_a, false);
        dev_a.add_vocab("PostgreSQL");
        dev_a.add_fix("post gress", "Postgres");
        let tpl_a = vec![Template {
            id: "c_standup".into(),
            name: "Stand-up".into(),
            about: "Daily sync".into(),
            sections: vec![crate::templates::Section { heading: "Done".into(), hint: "".into() }],
        }];

        // Sync Device A -> Cloud
        let rep_a = run_sync_with_transport(&dev_a, &tpl_a, &cloud, None).unwrap();
        assert!(rep_a.pushed >= 4);

        // Sync Cloud -> Device B
        let rep_b = run_sync_with_transport(&dev_b, &[], &cloud, None).unwrap();
        assert_eq!(rep_b.pulled, 4);
        let b_meetings = dev_b.meetings();
        assert_eq!(b_meetings.len(), 1);
        assert_eq!(b_meetings[0].title, "Launch Sync");
        let b_full = dev_b.meeting(b_meetings[0].id).unwrap();
        assert_eq!(b_full.my_notes, "my bullet");
        assert!(b_full.notes.contains("Ship Friday"));
        assert_eq!(dev_b.vocab(), vec!["PostgreSQL"]);
        assert_eq!(dev_b.fixes().len(), 1);
        assert_eq!(rep_b.merged_templates.as_ref().unwrap().len(), 1);

        // Steady-state re-sync transfers nothing
        let rep_idle = run_sync_with_transport(&dev_b, rep_b.merged_templates.as_ref().unwrap(), &cloud, None).unwrap();
        assert_eq!(rep_idle.pushed, 0);
        assert_eq!(rep_idle.pulled, 0);

        // Device B deletes the meeting -> sync pushes tombstone -> Device A deletes it cleanly (no resurrection!)
        std::thread::sleep(std::time::Duration::from_millis(5));
        dev_b.delete_meeting(b_meetings[0].id);
        let rep_b_del = run_sync_with_transport(&dev_b, rep_b.merged_templates.as_ref().unwrap(), &cloud, None).unwrap();
        assert_eq!(rep_b_del.pushed, 1);

        let rep_a_del = run_sync_with_transport(&dev_a, &tpl_a, &cloud, None).unwrap();
        assert_eq!(rep_a_del.deleted, 1);
        assert!(dev_a.meetings().is_empty());

        // Subsequent sync does NOT resurrect the deleted meeting
        let rep_a_again = run_sync_with_transport(&dev_a, &tpl_a, &cloud, None).unwrap();
        assert_eq!(rep_a_again.pulled, 0);
        assert!(dev_a.meetings().is_empty());
    }

    #[test]
    fn concurrent_edits_preserve_both_via_conflict_copy() {
        let cloud = MockCloud::default();
        let dev_a = mem_store();
        let dev_b = mem_store();

        let id_a = dev_a.try_begin_meeting("2026-12-10T10:00:00Z").unwrap();
        dev_a.set_meeting_notes(id_a, "Budget", "## Budget\n- Original");
        dev_a.update_my_notes(id_a, "initial");
        dev_a.set_meeting_live(id_a, false);
        run_sync_with_transport(&dev_a, &[], &cloud, None).unwrap();
        run_sync_with_transport(&dev_b, &[], &cloud, None).unwrap();
        let id_b = dev_b.meetings()[0].id;

        // Both devices edit notes AND my_notes concurrently while offline
        std::thread::sleep(std::time::Duration::from_millis(5));
        dev_a.set_meeting_notes(id_a, "Budget A", "## Budget\n- Cut 10%");
        dev_a.update_my_notes(id_a, "note from A");
        std::thread::sleep(std::time::Duration::from_millis(5));
        dev_b.set_meeting_notes(id_b, "Budget B", "## Budget\n- Cut 15%");
        dev_b.update_my_notes(id_b, "note from B");

        run_sync_with_transport(&dev_a, &[], &cloud, None).unwrap();
        let rep_b = run_sync_with_transport(&dev_b, &[], &cloud, None).unwrap();
        assert_eq!(rep_b.conflicts, 1);
        assert_eq!(dev_b.meetings().len(), 2, "must preserve conflict copy instead of dropping edits");
        assert!(dev_b.meetings().iter().any(|m| m.title.contains("(Conflict copy)")));
    }

    #[test]
    fn encrypted_vault_blocks_without_passphrase_and_unlocks_on_second_device() {
        let cloud = MockCloud::default();
        let dev_a = mem_store();
        let dev_b = mem_store();

        let id_a = dev_a.try_begin_meeting("2026-12-10T10:00:00Z").unwrap();
        dev_a.set_meeting_notes(id_a, "Secret Roadmap", "## Secret\n- Launch Project Orion");
        dev_a.set_meeting_live(id_a, false);

        let (_manifest, key_a) = enable_vault_encryption(&dev_a, &[], &cloud, "super-secret-pass").unwrap();
        // Verify cloud blob does not contain plaintext
        for (path, (_, bytes)) in cloud.files.lock().iter() {
            if path.starts_with("meetings/") {
                let s = String::from_utf8_lossy(bytes);
                assert!(!s.contains("Orion"), "meeting leaked plaintext in cloud: {s}");
            }
        }

        // Device B without passphrase gets NeedsPassphrase
        assert!(matches!(run_sync_with_transport(&dev_b, &[], &cloud, None), Err(SyncError::NeedsPassphrase)));
        // Wrong passphrase fails
        assert!(unlock_remote_vault(&cloud, "wrong-pass").is_err());
        // Correct passphrase unlocks & syncs
        let (_, key_b) = unlock_remote_vault(&cloud, "super-secret-pass").unwrap();
        let rep_b = run_sync_with_transport(&dev_b, &[], &cloud, Some(&key_b)).unwrap();
        assert!(rep_b.vault_encrypted);
        assert_eq!(dev_b.meetings()[0].title, "Secret Roadmap");

        // Disabling encryption re-uploads plaintext and allows unencrypted sync
        disable_vault_encryption(&dev_a, &[], &cloud).unwrap();
        let rep_plain = run_sync_with_transport(&dev_b, &[], &cloud, None).unwrap();
        assert!(!rep_plain.vault_encrypted);
        let _ = key_a;
    }
}
