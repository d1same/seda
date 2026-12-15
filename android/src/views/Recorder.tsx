import { useEffect, useRef, useState } from "react";
import { api, type Template } from "../lib/api";
import { android } from "../lib/android";

export type RecorderDraft = {
  title: string;
  myNotes: string;
  template: string;
};

const clock = (s: number) => {
  const m = Math.floor(s / 60);
  const sec = Math.floor(s % 60);
  return `${String(m).padStart(2, "0")}:${String(sec).padStart(2, "0")}`;
};

export default function Recorder({
  draft,
  onDraftChange,
  templates,
  onCreated,
}: {
  draft: RecorderDraft;
  onDraftChange: (patch: Partial<RecorderDraft>) => void;
  templates: Template[];
  onCreated: (id: number) => void;
}) {
  const [running, setRunning] = useState(() => android.getRecordingState().running);
  const [secs, setSecs] = useState(0);
  const [level, setLevel] = useState(0);
  const [silenced, setSilenced] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const [pendingWav, setPendingWav] = useState<{ path: string; title: string; myNotes: string; template: string } | null>(null);
  const startGraceUntil = useRef(0);

  useEffect(() => {
    const sync = () => {
      const st = android.getRecordingState();
      if (st.running || Date.now() >= startGraceUntil.current) {
        setRunning(st.running);
      }
      setSecs(st.secs);
      setLevel(st.level);
      setSilenced(st.silenced);
    };
    sync();
    // Poll rapidly only while recording; check gently while idle to avoid waking CPU/JNI constantly.
    const id = window.setInterval(sync, running ? 150 : 1200);
    return () => clearInterval(id);
  }, [running]);

  const finishImport = async (wavPath: string, callTitle: string, notes: string, tpl: string) => {
    setBusy(true);
    setErr("");
    try {
      const id = await api.importAudioWav(wavPath, callTitle, notes, tpl, "", true);
      setPendingWav(null);
      onDraftChange({ title: "", myNotes: "" });
      onCreated(id);
    } catch (e) {
      setPendingWav({ path: wavPath, title: callTitle, myNotes: notes, template: tpl });
      setErr(String(e));
    } finally {
      setBusy(false);
    }
  };

  const toggle = async () => {
    if (busy) return;
    setErr("");
    if (!running) {
      const res = android.startRecording();
      if (res.startsWith("ERR:")) {
        setErr(res.slice(4));
        return;
      }
      startGraceUntil.current = Date.now() + 2000;
      setRunning(true);
      setSecs(0);
    } else {
      setBusy(true);
      try {
        const wavPath = await android.stopRecording();
        startGraceUntil.current = 0;
        setRunning(false);
        const callTitle = draft.title.trim() || `Call ${new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`;
        await finishImport(wavPath, callTitle, draft.myNotes, draft.template);
      } catch (e) {
        setErr(String(e));
        setBusy(false);
      }
    }
  };

  return (
    <div className="scroll-pane">
      <div style={{ maxWidth: 640, margin: "0 auto" }}>
        <div className="rec-hero">
          <div className="kicker">{running ? "Recording in background" : "Tap to record a call or meeting"}</div>
          <div className="rec-timer">{clock(secs)}</div>
          <div className="meter-bar">
            <div className="meter-fill" style={{ width: `${Math.round(Math.min(1, level) * 100)}%` }} />
          </div>
          <button
            type="button"
            className={`rec-big-btn ${running ? "on" : ""}`}
            disabled={busy}
            onClick={toggle}
            aria-label={running ? "Stop recording and write notes" : "Start recording"}
          >
            <span className="inner" />
          </button>
          <div className="faint">{busy ? "Saving and starting transcription…" : running ? "Tap to stop & write notes" : "Tap to start"}</div>
        </div>

        {silenced && (
          <div className="err-box">
            <strong>Microphone muted during call.</strong> Enable <strong>Seda Call Recorder</strong> in <strong>Settings → Permissions</strong> so calls record cleanly.
          </div>
        )}

        {err && (
          <div className="err-box" style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 8 }}>
            <span>{err}</span>
            {pendingWav && (
              <button
                type="button"
                className="btn small accent"
                disabled={busy}
                onClick={() => finishImport(pendingWav.path, pendingWav.title, pendingWav.myNotes, pendingWav.template)}
              >
                Retry import
              </button>
            )}
          </div>
        )}

        <div style={{ display: "flex", gap: 8, marginBottom: 10 }}>
          <input
            className="field"
            dir="auto"
            aria-label="Recording title"
            placeholder="Title (optional)"
            value={draft.title}
            onChange={(e) => onDraftChange({ title: e.target.value })}
          />
          <select
            className="field"
            aria-label="Note template"
            style={{ width: 150, flex: "none" }}
            value={draft.template}
            onChange={(e) => onDraftChange({ template: e.target.value })}
          >
            {templates.map((t) => (
              <option key={t.id} value={t.id}>{t.name}</option>
            ))}
          </select>
        </div>

        <div className="kicker" style={{ marginBottom: 6 }}>My notes (kept &amp; combined into your final notes)</div>
        <textarea
          className="notepad"
          dir="auto"
          aria-label="My notes"
          value={draft.myNotes}
          onChange={(e) => onDraftChange({ myNotes: e.target.value })}
          placeholder={"# Topic\n- key point to remember\n- follow up on Thursday"}
        />
      </div>
    </div>
  );
}
