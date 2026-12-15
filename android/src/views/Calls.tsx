import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, type ChatTurn, type Meeting, type SearchHit, type Segment, type Template } from "../lib/api";
import { android, type DetectedCall } from "../lib/android";

export type ImportProg = { id: number; stage: "transcribing" | "notes" | "done"; pct: number; segs?: number };

const ASK_CHIPS = [
  {
    label: "Ticket note",
    prompt: "Write a clean, professional ticket work-log update ready to copy and paste directly into a ticket time entry (no intro or closing text, no Markdown headings or **bold**). List each step taken, check verified, change made, and current status as its own clear \"- \" bullet starting with a past-tense action verb (e.g., Migrated, Configured, Updated, Verified, Investigated, Coordinated), keeping concrete technical details, system/account names, and outcomes. If there are any pending follow-ups or next steps, add a blank line at the bottom, then \"Follow-up:\" followed by \"- \" bullets for what still needs to be done (include owner and timing if mentioned). Omit \"Follow-up:\" if nothing remains.",
  },
  {
    label: "Short email",
    prompt: "Write a short, friendly follow-up email with simple - bullets ready to copy and paste (no intro/outro chatter).",
  },
  { label: "Action items", prompt: "What did I agree to do? List action items and owners briefly." },
  { label: "Shorten notes", prompt: "Shorten the saved call notes while keeping key facts, decisions, and next steps." },
];

const displayAskTurn = (text: string) => ASK_CHIPS.find((c) => c.prompt === text)?.label ?? text;

const fmtDur = (secs: number) => {
  const s = Math.max(0, Math.round(secs));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  const r = s % 60;
  return r > 0 ? `${m}m ${r}s` : `${m}m`;
};

const fmtTime = (secs: number) => {
  const m = Math.floor(secs / 60);
  const s = Math.floor(secs % 60);
  return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
};

const dayLabel = (iso: string) => {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "Recent";
  const now = new Date();
  const startOf = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const diff = Math.round((startOf(now) - startOf(d)) / 86400000);
  if (diff === 0) return "Today";
  if (diff === 1) return "Yesterday";
  return d.toLocaleDateString(undefined, {
    weekday: "short",
    month: "short",
    day: "numeric",
    ...(d.getFullYear() !== now.getFullYear() ? { year: "numeric" } : {}),
  });
};

const timeShort = (iso: string) => {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
};

function renderInline(text: string) {
  const parts = text.split(/(\*\*[^*]+\*\*)/g);
  return parts.map((p, i) =>
    p.startsWith("**") && p.endsWith("**") && p.length > 4
      ? <strong key={i}>{p.slice(2, -2)}</strong>
      : <span key={i}>{p}</span>
  );
}

function normalizeForMatch(s: string) {
  return s
    .toLowerCase()
    .replace(/^[\s#\-*\[\]xX•]+/, "")
    .replace(/[^\p{L}\p{N}]+/gu, " ")
    .trim();
}

function NotesView({
  notes,
  myNotes,
  onToggleTask,
}: {
  notes: string;
  myNotes: string;
  onToggleTask: (lineIdx: number) => void;
}) {
  const mineSet = useMemo(() => {
    const out: string[] = [];
    for (const l of myNotes.split("\n")) {
      const n = normalizeForMatch(l);
      if (n.length >= 6) out.push(n);
    }
    return out;
  }, [myNotes]);

  const isFromMine = (line: string) => {
    if (mineSet.length === 0) return false;
    const n = normalizeForMatch(line);
    if (n.length < 4) return false;
    return mineSet.some((m) => n.includes(m) || m.includes(n));
  };

  const lines = notes.split("\n");
  return (
    <div className={`notes ${mineSet.length > 0 ? "has-mine" : ""}`}>
      {lines.map((raw, idx) => {
        const t = raw.trim();
        if (!t) return <div key={idx} style={{ height: 6 }} />;
        const headingMatch = t.match(/^#{1,6}\s+(.*)$/);
        if (headingMatch) return <h3 key={idx} dir="auto">{renderInline(headingMatch[1])}</h3>;

        const taskMatch = raw.match(/^([ \t]*)[-*•]\s+\[([ xX])\]\s+(.*)$/);
        if (taskMatch) {
          const indent = taskMatch[1].replace(/\t/g, "  ").length;
          const depth = Math.min(2, Math.floor(indent / 2));
          const done = taskMatch[2].toLowerCase() === "x";
          const mine = isFromMine(taskMatch[3]);
          return (
            <div
              key={idx}
              dir="auto"
              className={`task ${done ? "done" : ""} ${mine ? "mine" : "ai"}`}
              data-depth={depth}
              style={depth > 0 ? { marginInlineStart: depth * 16 } : undefined}
            >
              <button
                type="button"
                role="checkbox"
                aria-checked={done}
                className={`box ${done ? "on" : ""}`}
                onClick={() => onToggleTask(idx)}
                aria-label={done ? "Mark incomplete" : "Mark complete"}
              />
              <span className="task-text">{renderInline(taskMatch[3])}</span>
            </div>
          );
        }

        const bulletMatch = raw.match(/^([ \t]*)[-*•]\s+(.*)$/);
        if (bulletMatch) {
          const indent = bulletMatch[1].replace(/\t/g, "  ").length;
          const depth = Math.min(2, Math.floor(indent / 2));
          const mine = isFromMine(bulletMatch[2]);
          return (
            <div
              key={idx}
              dir="auto"
              className={`bullet ${depth > 0 ? "sub" : ""} ${mine ? "mine" : "ai"}`}
              data-depth={depth}
              style={depth > 0 ? { marginInlineStart: depth * 16 } : undefined}
            >
              {renderInline(bulletMatch[2])}
            </div>
          );
        }

        const mine = isFromMine(t);
        return <p key={idx} dir="auto" className={mine ? "mine" : "ai"} style={{ margin: "6px 0" }}>{renderInline(t)}</p>;
      })}
    </div>
  );
}

export default function Calls({
  meetings,
  openId,
  onOpen,
  templates,
  detected,
  scanning,
  importingKey,
  progress,
  onScan,
  onImportDetected,
  onPickAudio,
  llmReady,
  userName,
}: {
  meetings: Meeting[];
  openId: number | null;
  onOpen: (id: number | null) => void;
  templates: Template[];
  detected: DetectedCall[];
  scanning: boolean;
  importingKey: string | null;
  progress: ImportProg | null;
  onScan: () => void;
  onImportDetected: (call: DetectedCall) => void;
  onPickAudio: () => void;
  llmReady: boolean;
  userName?: string;
}) {
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<SearchHit[] | null>(null);
  const [doc, setDoc] = useState<Meeting | null>(null);
  const [docLoading, setDocLoading] = useState(false);
  const [tab, setTab] = useState<"notes" | "mine" | "transcript">("notes");
  const [editing, setEditing] = useState(false);
  const [draftTitle, setDraftTitle] = useState("");
  const [draftNotes, setDraftNotes] = useState("");
  const [draftMine, setDraftMine] = useState("");
  const [chat, setChat] = useState<ChatTurn[]>([]);
  const [askInput, setAskInput] = useState("");
  const [asking, setAsking] = useState(false);
  const [splitting, setSplitting] = useState(false);
  const [docErr, setDocErr] = useState("");
  const [copied, setCopied] = useState("");
  const [confirmDel, setConfirmDel] = useState(false);

  const askEndRef = useRef<HTMLDivElement | null>(null);
  const searchSeqRef = useRef(0);
  const docSeqRef = useRef(0);
  const askGenRef = useRef(0);
  const editingRef = useRef(false);
  const titleDirtyRef = useRef(false);
  const notesDirtyRef = useRef(false);
  const mineDirtyRef = useRef(false);
  const draftMineRef = useRef("");
  const docIdRef = useRef<number | null>(null);
  const mineSaveTimer = useRef<number | undefined>(undefined);
  const toastTimer = useRef<number | undefined>(undefined);

  editingRef.current = editing;
  draftMineRef.current = draftMine;
  docIdRef.current = doc?.id ?? null;

  const flash = useCallback((msg: string, ms = 1500) => {
    setCopied(msg);
    window.clearTimeout(toastTimer.current);
    toastTimer.current = window.setTimeout(() => setCopied(""), ms);
  }, []);

  const flushMyNotes = useCallback(async () => {
    window.clearTimeout(mineSaveTimer.current);
    const id = docIdRef.current;
    if (id != null && mineDirtyRef.current) {
      mineDirtyRef.current = false;
      try {
        await api.meetingUpdateMyNotes(id, draftMineRef.current);
      } catch {
        // Restore dirty flag so user doesn't silently lose unsaved edits
        mineDirtyRef.current = true;
      }
    }
  }, []);

  useEffect(() => {
    return () => {
      window.clearTimeout(toastTimer.current);
      window.clearTimeout(mineSaveTimer.current);
      if (docIdRef.current != null && mineDirtyRef.current) {
        api.meetingUpdateMyNotes(docIdRef.current, draftMineRef.current).catch(() => {});
      }
    };
  }, []);

  // Debounced search with monotonic sequence guard
  useEffect(() => {
    const q = query.trim();
    const seq = ++searchSeqRef.current;
    if (!q) {
      setHits(null);
      return;
    }
    const t = window.setTimeout(() => {
      api
        .meetingsSearch(q)
        .then((res) => {
          if (seq === searchSeqRef.current) setHits(res);
        })
        .catch(() => {
          if (seq === searchSeqRef.current) setHits([]);
        });
    }, 180);
    return () => clearTimeout(t);
  }, [query]);

  // Load opened meeting; when `reset` is false (background refresh), never clobber active edits
  const loadDoc = useCallback(async (id: number, reset: boolean) => {
    const seq = ++docSeqRef.current;
    if (reset) setDocLoading(true);
    try {
      const m = await api.meetingGet(id);
      if (seq !== docSeqRef.current) return;
      setDoc(m);
      if (m) {
        if (reset || (!editingRef.current && !titleDirtyRef.current)) {
          setDraftTitle(m.title || m.cal || "Untitled call");
        }
        if (reset || (!editingRef.current && !notesDirtyRef.current)) {
          setDraftNotes(m.notes);
        }
        if (reset || !mineDirtyRef.current) {
          setDraftMine(m.my_notes);
        }
        try {
          setChat(JSON.parse(m.chat || "[]"));
        } catch {
          setChat([]);
        }
      }
    } catch (e) {
      if (seq === docSeqRef.current) setDocErr(String(e));
    } finally {
      if (seq === docSeqRef.current && reset) setDocLoading(false);
    }
  }, []);

  // Reset editor state ONLY when switching calls
  useEffect(() => {
    if (docIdRef.current != null && docIdRef.current !== openId && mineDirtyRef.current) {
      api.meetingUpdateMyNotes(docIdRef.current, draftMineRef.current).catch(() => {});
    }
    window.clearTimeout(mineSaveTimer.current);
    titleDirtyRef.current = false;
    notesDirtyRef.current = false;
    mineDirtyRef.current = false;
    setEditing(false);
    setConfirmDel(false);
    setDocErr("");
    if (openId == null) {
      docSeqRef.current++;
      setDoc(null);
      setDocLoading(false);
      return;
    }
    setDoc((cur) => (cur?.id === openId ? cur : null));
    loadDoc(openId, true);
  }, [openId, loadDoc]);

  // Refresh open call quietly when meetings list changes in background
  useEffect(() => {
    if (openId == null) return;
    loadDoc(openId, false);
  }, [meetings, openId, loadDoc]);

  useEffect(() => {
    askEndRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [chat.length, asking]);

  const hitMap = useMemo(() => {
    const map = new Map<number, SearchHit>();
    hits?.forEach((h) => map.set(h.id, h));
    return map;
  }, [hits]);

  // Keep chronological order when searching so date headers never duplicate
  const visibleMeetings = useMemo(() => {
    if (!hits) return meetings;
    return meetings.filter((m) => hitMap.has(m.id));
  }, [meetings, hits, hitMap]);

  const grouped = useMemo(() => {
    const groups: { day: string; items: Meeting[] }[] = [];
    for (const m of visibleMeetings) {
      const day = dayLabel(m.ts);
      const last = groups[groups.length - 1];
      if (last && last.day === day) last.items.push(m);
      else groups.push({ day, items: [m] });
    }
    return groups;
  }, [visibleMeetings]);

  const segments: Segment[] = useMemo(() => {
    if (!doc) return [];
    try {
      return JSON.parse(doc.transcript || "[]");
    } catch {
      return [];
    }
  }, [doc]);

  const docBusy = !!(doc && progress && progress.id === doc.id && progress.stage !== "done");
  const hasContent = !!(doc && (segments.length > 0 || doc.my_notes.trim().length > 0));
  const notesPending = !!(doc && (docBusy || (llmReady && !doc.title.trim() && !doc.notes.trim() && hasContent)));

  const saveTitle = async () => {
    if (!doc) return;
    titleDirtyRef.current = false;
    const t = draftTitle.trim() || "Call notes";
    if (t !== doc.title) {
      try {
        await api.meetingSaveNotes(doc.id, t, editingRef.current ? draftNotes : doc.notes);
      } catch (e) {
        setDocErr(String(e));
      }
    }
  };

  const saveEdit = async () => {
    if (!doc) return;
    try {
      await api.meetingSaveNotes(doc.id, draftTitle.trim() || "Call notes", draftNotes);
      titleDirtyRef.current = false;
      notesDirtyRef.current = false;
      setEditing(false);
    } catch (e) {
      setDocErr(String(e));
    }
  };

  const toggleTask = async (lineIdx: number) => {
    if (!doc) return;
    const lines = doc.notes.split("\n");
    const line = lines[lineIdx];
    if (!line) return;
    lines[lineIdx] = line.replace(/\[([ xX])\]/, (_, c) => (c === " " ? "[x]" : "[ ]"));
    const next = lines.join("\n");
    setDoc({ ...doc, notes: next });
    setDraftNotes(next);
    try {
      await api.meetingSaveNotes(doc.id, doc.title || draftTitle, next);
    } catch (e) {
      setDocErr(String(e));
    }
  };

  const onMineChange = (v: string) => {
    setDraftMine(v);
    mineDirtyRef.current = true;
    window.clearTimeout(mineSaveTimer.current);
    mineSaveTimer.current = window.setTimeout(() => {
      flushMyNotes();
    }, 500);
  };

  const handleCopy = async (what: "notes" | "mine" | "transcript" | "all") => {
    if (!doc) return;
    try {
      if (what === "mine" || what === "all") await flushMyNotes();
      const text = await api.meetingExportText(doc.id, what);
      android.copyText(text);
      flash("Copied");
    } catch (e) {
      setDocErr(String(e));
    }
  };

  const handleShare = async (what: "notes" | "mine" | "transcript" | "all") => {
    if (!doc) return;
    try {
      if (what === "mine" || what === "all") await flushMyNotes();
      const text = await api.meetingExportText(doc.id, what);
      android.shareText(doc.title || "Call notes", text);
    } catch (e) {
      setDocErr(String(e));
    }
  };

  const handleTemplateChange = async (tpl: string) => {
    if (!doc) return;
    setDocErr("");
    try {
      await api.meetingSetTemplate(doc.id, tpl === "auto" ? "" : tpl);
    } catch (e) {
      setDocErr(String(e));
    }
  };

  const handleRebuild = async () => {
    if (!doc) return;
    setDocErr("");
    try {
      await flushMyNotes();
      await api.meetingUpdateMyNotes(doc.id, draftMineRef.current);
      mineDirtyRef.current = false;
      await api.meetingRebuild(doc.id);
      setTab("notes");
    } catch (e) {
      setDocErr(String(e));
    }
  };

  const handleSplit = async () => {
    if (!doc || splitting) return;
    setDocErr("");
    setSplitting(true);
    try {
      const ids = await api.meetingSplit(doc.id);
      flash(`Split into ${ids.length} calls`, 2500);
      await loadDoc(doc.id, false);
    } catch (e) {
      setDocErr(String(e));
    } finally {
      setSplitting(false);
    }
  };

  const handleAsk = async (q: string) => {
    const trimmed = q.trim();
    if (!doc || !trimmed || asking) return;
    const gen = ++askGenRef.current;
    const callId = doc.id;
    setDocErr("");
    setAsking(true);
    setAskInput("");
    try {
      const updated = await api.meetingAsk(callId, trimmed);
      if (gen === askGenRef.current && docIdRef.current === callId) {
        setChat(updated);
        await loadDoc(callId, false);
      }
    } catch (e) {
      if (gen === askGenRef.current) {
        setDocErr(String(e));
        setAskInput(trimmed);
      }
    } finally {
      if (gen === askGenRef.current) setAsking(false);
    }
  };

  const handleDelete = async () => {
    if (!doc) return;
    if (!confirmDel) {
      setConfirmDel(true);
      return;
    }
    const id = doc.id;
    mineDirtyRef.current = false;
    onOpen(null);
    await api.meetingDelete(id).catch(() => {});
  };

  const handleBack = async () => {
    await flushMyNotes();
    onOpen(null);
  };

  const tplOptions = useMemo(() => {
    if (templates.length === 0) return [{ id: "auto", name: "Auto" }];
    return templates;
  }, [templates]);

  const speakerLabel = (who: string) => {
    if (who === "You" && userName?.trim()) return userName.trim();
    return who || "Call";
  };

  return (
    <div className={`calls-split ${openId != null ? "has-open" : ""}`}>
      {/* Left / List pane */}
      <div className="calls-list-pane">
        <div style={{ padding: "10px 14px 8px", display: "flex", gap: 8, borderBottom: "1px solid var(--rule)" }}>
          <input
            className="field"
            dir="auto"
            aria-label="Search calls, people, notes"
            placeholder="Search calls, people, notes…"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
          <button className="btn small" type="button" onClick={onPickAudio} title="Import any audio file">
            + Audio
          </button>
        </div>

        <div className="scroll-pane">
          {progress && progress.stage !== "done" && (
            <div className="card" style={{ borderColor: "var(--accent)" }}>
              <div style={{ display: "flex", justifyContent: "space-between", fontSize: 13, fontWeight: 500 }}>
                <span>
                  {progress.stage === "transcribing"
                    ? `Transcribing call…${progress.segs ? ` (${progress.segs} lines)` : ""}`
                    : "Writing notes…"}
                </span>
                <span className="kicker">{progress.stage === "transcribing" ? `${progress.pct}%` : "AI"}</span>
              </div>
              <div className="prog-track">
                <div className="prog-fill" style={{ width: `${progress.stage === "notes" ? 100 : Math.max(8, progress.pct)}%` }} />
              </div>
            </div>
          )}

          {detected.length > 0 && (
            <div className="detected-box">
              <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", marginBottom: 4 }}>
                <span className="kicker" style={{ color: "var(--accent)" }}>New phone call recordings ({detected.length})</span>
                <button className="btn ghost small" type="button" onClick={onScan} disabled={scanning}>
                  {scanning ? "Scanning…" : "Refresh"}
                </button>
              </div>
              {detected.slice(0, 5).map((c) => (
                <div key={c.key} className="detected-row">
                  <div className="detected-name" dir="auto">{c.name}</div>
                  <button
                    className="btn accent small"
                    type="button"
                    disabled={importingKey !== null}
                    onClick={() => onImportDetected(c)}
                  >
                    {importingKey === c.key ? "Importing…" : "Take notes"}
                  </button>
                </div>
              ))}
            </div>
          )}

          {visibleMeetings.length === 0 ? (
            <div className="card" style={{ textAlign: "center", padding: "28px 16px" }}>
              <div style={{ fontWeight: 600, fontSize: 16, marginBottom: 6 }}>
                {query.trim() ? "No matching calls" : "No call notes yet"}
              </div>
              <div className="faint" style={{ marginBottom: 14 }}>
                {query.trim()
                  ? "Try a different keyword."
                  : "Make a phone call, tap Record below, or import any audio file — Seda transcribes and writes notes privately on your phone."}
              </div>
              {!query.trim() && (
                <div style={{ display: "flex", gap: 8, justifyContent: "center", flexWrap: "wrap" }}>
                  <button className="btn accent small" type="button" onClick={onPickAudio}>Import audio file</button>
                  <button className="btn small" type="button" onClick={onScan} disabled={scanning}>
                    {scanning ? "Scanning…" : "Scan call folder"}
                  </button>
                </div>
              )}
            </div>
          ) : (
            grouped.map((g, gi) => (
              <div key={`${g.day}-${gi}`}>
                <div className="kicker day-hdr">{g.day}</div>
                {g.items.map((m) => {
                  const hit = hitMap.get(m.id);
                  const title = m.title.trim() || (m.cal || "").trim() || "Untitled call";
                  const busy = progress && progress.id === m.id && progress.stage !== "done";
                  return (
                    <button
                      key={m.id}
                      type="button"
                      className={`call-row ${openId === m.id ? "active" : ""}`}
                      onClick={() => onOpen(m.id)}
                    >
                      <div className="call-row-top">
                        <span className="call-row-title" dir="auto">{title}</span>
                        <span className="call-row-meta">
                          {busy ? "Working…" : `${timeShort(m.ts)} · ${fmtDur(m.secs)}`}
                        </span>
                      </div>
                      {hit && hit.snippet[1] ? (
                        <div className="call-snip" dir="auto">
                          {hit.snippet[0]}<mark>{hit.snippet[1]}</mark>{hit.snippet[2]}
                        </div>
                      ) : m.people ? (
                        <div className="call-snip" dir="auto">
                          {m.people.split(" | ").filter(Boolean).join(", ")}
                        </div>
                      ) : null}
                    </button>
                  );
                })}
              </div>
            ))
          )}
        </div>
      </div>

      {/* Right / Document pane */}
      {openId != null && !doc && (
        <div className="calls-doc-pane">
          <div className="doc-head">
            <button className="btn ghost small" type="button" onClick={handleBack}>← Calls</button>
          </div>
          <div className="scroll-pane">
            <div className="card" style={{ maxWidth: 480, margin: "24px auto", textAlign: "center" }}>
              <div className="faint">{docLoading ? "Loading call…" : docErr || "This call is no longer available."}</div>
            </div>
          </div>
        </div>
      )}

      {openId != null && doc && (
        <div className="calls-doc-pane">
          <div className="doc-head">
            <button className="btn ghost small" type="button" onClick={handleBack}>← Calls</button>
            <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
              {copied && <span className="kicker" style={{ color: "var(--ok)" }}>{copied}</span>}
              <button className="btn small" type="button" onClick={() => handleCopy(tab === "transcript" ? "transcript" : tab === "mine" ? "mine" : "notes")}>
                Copy
              </button>
              <button className="btn small primary" type="button" onClick={() => handleShare(tab === "transcript" ? "transcript" : tab === "mine" ? "mine" : "notes")}>
                Share
              </button>
              <button className="btn small danger" type="button" onClick={handleDelete}>
                {confirmDel ? "Confirm?" : "Delete"}
              </button>
            </div>
          </div>

          <div className="scroll-pane">
            <div style={{ maxWidth: 720, margin: "0 auto" }}>
              <input
                className="doc-title-input"
                dir="auto"
                aria-label="Call title"
                value={draftTitle}
                onChange={(e) => {
                  titleDirtyRef.current = true;
                  setDraftTitle(e.target.value);
                }}
                onBlur={saveTitle}
                placeholder="Call title"
              />
              <div className="faint" style={{ display: "flex", gap: 10, flexWrap: "wrap", alignItems: "center" }}>
                <span>{new Date(doc.ts).toLocaleString([], { weekday: "short", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}</span>
                <span>·</span>
                <span>{fmtDur(doc.secs)}</span>
                {doc.people && (
                  <>
                    <span>·</span>
                    <span dir="auto">{doc.people.split(" | ").filter(Boolean).join(", ")}</span>
                  </>
                )}
              </div>

              <div className="tabs" role="tablist" aria-label="Call view">
                <button type="button" role="tab" aria-selected={tab === "notes"} className={`tab ${tab === "notes" ? "on" : ""}`} onClick={() => setTab("notes")}>Notes</button>
                <button type="button" role="tab" aria-selected={tab === "mine"} className={`tab ${tab === "mine" ? "on" : ""}`} onClick={() => setTab("mine")}>My notes</button>
                <button type="button" role="tab" aria-selected={tab === "transcript"} className={`tab ${tab === "transcript" ? "on" : ""}`} onClick={() => setTab("transcript")}>
                  Transcript ({segments.length})
                </button>
                <select
                  className="tpl-select"
                  value={doc.template || "auto"}
                  onChange={(e) => handleTemplateChange(e.target.value)}
                  aria-label="Note template"
                >
                  {tplOptions.map((t) => (
                    <option key={t.id} value={t.id}>{t.name}</option>
                  ))}
                </select>
              </div>

              {docErr && <div className="err-box">{docErr}</div>}

              {tab === "notes" && (
                <div>
                  {notesPending && !editing ? (
                    <div className="card">
                      <div style={{ fontWeight: 500 }}>
                        {progress && progress.id === doc.id && progress.stage === "transcribing"
                          ? `Transcribing… ${progress.pct}%${segments.length > 0 ? ` · ${segments.length} lines ready` : ""}`
                          : "Writing notes…"}
                      </div>
                      <div className="faint" style={{ marginTop: 4 }}>
                        {segments.length > 0
                          ? "Transcript lines are streaming live — switch to the Transcript tab to read them now."
                          : "You can add points in “My notes” while it finishes."}
                      </div>
                      <div className="prog-track">
                        <div className="prog-fill" style={{ width: `${progress && progress.id === doc.id && progress.stage === "transcribing" ? Math.max(8, progress.pct) : 100}%` }} />
                      </div>
                      <div style={{ marginTop: 10, display: "flex", gap: 8, flexWrap: "wrap" }}>
                        {segments.length > 0 && (
                          <button className="btn small" type="button" onClick={() => setTab("transcript")}>
                            View transcript ({segments.length})
                          </button>
                        )}
                        {!docBusy && (
                          <>
                            <button className="btn small accent" type="button" disabled={!llmReady} onClick={() => api.meetingRenotes(doc.id)}>
                              Retry notes
                            </button>
                            <button className="btn small ghost" type="button" onClick={() => setEditing(true)}>
                              Edit manually
                            </button>
                          </>
                        )}
                      </div>
                    </div>
                  ) : editing ? (
                    <div>
                      <textarea
                        className="notepad"
                        dir="auto"
                        aria-label="Edit notes"
                        style={{ minHeight: 320 }}
                        value={draftNotes}
                        onChange={(e) => {
                          notesDirtyRef.current = true;
                          setDraftNotes(e.target.value);
                        }}
                      />
                      <div style={{ display: "flex", gap: 8, marginTop: 10 }}>
                        <button className="btn primary small" type="button" onClick={saveEdit}>Save</button>
                        <button
                          className="btn small"
                          type="button"
                          onClick={() => {
                            notesDirtyRef.current = false;
                            setDraftNotes(doc.notes);
                            setEditing(false);
                          }}
                        >
                          Cancel
                        </button>
                      </div>
                    </div>
                  ) : (
                    <div>
                      {doc.notes.trim() ? (
                        <NotesView notes={doc.notes} myNotes={doc.my_notes} onToggleTask={toggleTask} />
                      ) : (
                        <div className="faint">No notes yet.</div>
                      )}
                      <div style={{ display: "flex", gap: 8, marginTop: 18, flexWrap: "wrap" }}>
                        <button className="btn small" type="button" onClick={() => setEditing(true)}>Edit notes</button>
                        <button
                          className="btn small"
                          type="button"
                          disabled={!llmReady}
                          onClick={() => api.meetingRenotes(doc.id)}
                        >
                          Rewrite notes
                        </button>
                        {segments.length >= 4 && (
                          <button
                            className="btn small"
                            type="button"
                            disabled={!llmReady || splitting}
                            onClick={handleSplit}
                          >
                            {splitting ? "Splitting…" : "Split calls"}
                          </button>
                        )}
                        <button className="btn small ghost" type="button" onClick={() => handleShare("all")}>
                          Share notes + transcript
                        </button>
                      </div>
                    </div>
                  )}
                </div>
              )}

              {tab === "mine" && (
                <div>
                  <div className="faint" style={{ marginBottom: 8 }}>
                    Jot your own bullets here, then tap Rebuild so Seda weaves the transcript around your notes.
                  </div>
                  <textarea
                    className="notepad"
                    dir="auto"
                    aria-label="My notes"
                    value={draftMine}
                    onChange={(e) => onMineChange(e.target.value)}
                    onBlur={() => { void flushMyNotes(); }}
                    placeholder={"- key takeaway\n- follow up with team"}
                  />
                  <div style={{ display: "flex", gap: 8, marginTop: 10 }}>
                    <button className="btn accent small" type="button" disabled={!llmReady} onClick={handleRebuild}>
                      Rebuild notes with mine
                    </button>
                    <button
                      className="btn small"
                      type="button"
                      onClick={async () => {
                        await flushMyNotes();
                        flash("Saved");
                      }}
                    >
                      Save
                    </button>
                  </div>
                </div>
              )}

              {tab === "transcript" && (
                <div className="transcript">
                  {segments.length === 0 ? (
                    <div className="faint">No transcript segments yet.</div>
                  ) : (
                    segments.map((s, idx) => (
                      <div key={idx} className="t-line">
                        <div className="t-head">
                          <span dir="auto">{speakerLabel(s.who)}</span>
                          <span>{fmtTime(s.start)}</span>
                        </div>
                        <div className="t-text" dir="auto">{s.text}</div>
                      </div>
                    ))
                  )}
                </div>
              )}
            </div>
          </div>

          {/* Docked Ask bar for this call */}
          <div className="ask-dock">
            {(chat.length > 0 || asking) && (
              <div className="ask-log">
                {chat.map((c, i) => (
                  <div key={i} className={`bubble ${c.role}`}>
                    <div dir="auto">{c.role === "you" ? displayAskTurn(c.text) : c.text}</div>
                    {c.role === "ai" && (
                      <div className="bubble-foot">
                        {c.edited ? <span className="kicker edited" style={{ color: "var(--accent)" }}>Notes updated</span> : <span />}
                        <button
                          type="button"
                          className="btn ghost small bubble-copy"
                          style={{ padding: "2px 8px", fontSize: 11.5 }}
                          onClick={() => {
                            android.copyText(c.text);
                            flash("Copied");
                          }}
                        >
                          Copy
                        </button>
                      </div>
                    )}
                  </div>
                ))}
                {asking && <div className="bubble ai">Thinking…</div>}
                <div ref={askEndRef} />
              </div>
            )}
            {chat.length === 0 && !asking && (
              <div className="chips">
                {ASK_CHIPS.map((s) => (
                  <button key={s.label} type="button" className="chip" disabled={!llmReady || asking} onClick={() => handleAsk(s.prompt)}>
                    {s.label}
                  </button>
                ))}
              </div>
            )}
            <form
              className="ask-form"
              onSubmit={(e) => {
                e.preventDefault();
                handleAsk(askInput);
              }}
            >
              <input
                className="field"
                dir="auto"
                aria-label="Ask about this call"
                placeholder={llmReady ? "Ask about this call or tell Seda to edit notes…" : "Notes AI is loading…"}
                disabled={!llmReady || asking}
                value={askInput}
                onChange={(e) => setAskInput(e.target.value)}
              />
              {chat.length > 0 && (
                <button
                  type="button"
                  className="btn ghost small"
                  disabled={asking}
                  onClick={() => {
                    askGenRef.current++;
                    api.meetingClearChat(doc.id).catch(() => {});
                    setChat([]);
                  }}
                >
                  Clear
                </button>
              )}
              <button className="btn primary small" type="submit" disabled={!llmReady || asking || !askInput.trim()}>
                Ask
              </button>
            </form>
          </div>
        </div>
      )}
    </div>
  );
}
