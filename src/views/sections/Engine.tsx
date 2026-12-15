import { useEffect, useState } from "react";
import { api, type Settings, type Status } from "../../lib/api";
import { Head, Row, type Update } from "./ui";

function PathField({ label, value, settingKey }: { label: string; value: string; settingKey: "whisper_model" | "llm_model" | "llm_server" }) {
  const [v, setV] = useState(value);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => { setV(value); }, [value]);
  const save = async () => {
    setBusy(true);
    setErr("");
    try {
      await api.updateSetting(settingKey, v);
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 4, width: "100%" }}>
      <div style={{ display: "flex", gap: 8, width: "100%" }}>
        <input className="field mono" style={{ fontSize: 12 }} aria-label={label} value={v} onChange={(e) => { setV(e.target.value); setErr(""); }} spellCheck={false} />
        <button className="btn small" disabled={busy || v === value} onClick={save}>{busy ? "Saving…" : "Apply"}</button>
      </div>
      {err && <div className="error-text">{err}</div>}
    </div>
  );
}

const lamp = (s: string) => (s === "ready" ? "ok" : s === "loading" ? "busy" : s === "error" ? "err" : "");
const fileName = (p: string) => p.split(/[\\/]/).pop() || "";

export default function Engine({ settings, status, embedded }: { settings: Settings; update: Update; status: Status; embedded?: boolean }) {
  const asrLabel = status.asr_model || fileName(settings.whisper_model) || "Not downloaded";
  const asrDevice = status.asr_gpu === true ? " · GPU" : status.asr_gpu === false ? " · CPU" : "";
  const llmLabel = status.llm === "off" ? "Off (speech-only mode)" : status.llm_model || fileName(settings.llm_model) || "Not downloaded";

  return (
    <>
      {!embedded && <Head n="Engine" title="Models on this PC" />}
      <Row title="Models" help="Runs locally on your graphics card (or CPU fallback). Restart after changing a file below.">
        <button className="btn" onClick={() => api.reloadModels()}>Restart models</button>
      </Row>
      <Row top title="Speech model" help={<><span className={`lamp ${lamp(status.asr)}`} style={{ display: "inline-block", marginRight: 6 }} />{asrLabel}{asrDevice}</>}>
        <PathField label="Speech model path" settingKey="whisper_model" value={settings.whisper_model} />
        {status.asr_error && <div className="error-text">{status.asr_error}</div>}
      </Row>
      <Row top title="Writing AI" help={<><span className={`lamp ${lamp(status.llm)}`} style={{ display: "inline-block", marginRight: 6 }} />{llmLabel}</>}>
        <PathField label="Writing AI model path" settingKey="llm_model" value={settings.llm_model} />
        {status.llm_error && <div className="error-text">{status.llm_error}</div>}
      </Row>
      <Row top title="AI server" help="llama.cpp server (local), started and stopped automatically by Seda.">
        <PathField label="AI server path" settingKey="llm_server" value={settings.llm_server} />
      </Row>
      <TestRow />
      <Row title="Your data" help="History, recordings, learned fixes and settings.">
        <button className="btn" onClick={() => api.openDataFolder()}>Open folder</button>
      </Row>
    </>
  );
}

type Result = Awaited<ReturnType<typeof api.testFile>>;

function TestRow() {
  const [path, setPath] = useState("");
  const [style, setStyle] = useState("");
  const [busy, setBusy] = useState(false);
  const [res, setRes] = useState<Result | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const run = async () => {
    setBusy(true); setErr(null); setRes(null);
    try { setRes(await api.testFile(path, style)); } catch (e) { setErr(String(e)); }
    setBusy(false);
  };
  return (
    <Row top title="Test with a recording" help="Run any .wav file through the whole pipeline without pasting, to check accuracy and speed.">
      <div style={{ display: "flex", gap: 8, width: "100%" }}>
        <input className="field mono" style={{ fontSize: 12 }} aria-label="Recording WAV path" placeholder="C:\path\to\recording.wav" value={path} onChange={(e) => setPath(e.target.value)} spellCheck={false} />
        <select className="field" style={{ width: 120 }} aria-label="Writing style" value={style} onChange={(e) => setStyle(e.target.value)}>
          <option value="">Plain</option>
          <option value="email">Email</option>
          <option value="ticket">Ticket</option>
          <option value="chat">Chat</option>
        </select>
        <button className="btn primary" disabled={!path || busy} onClick={run}>{busy ? "Running…" : "Run"}</button>
      </div>
      {err && <div className="error-text">{err}</div>}
      {res && (
        <div style={{ width: "100%", marginTop: 6 }}>
          <div className="label" style={{ margin: "8px 0 4px" }}>Heard · {(res.asr_ms / 1000).toFixed(2)}s for {res.secs.toFixed(1)}s of audio</div>
          <div dir="auto" className="muted" style={{ unicodeBidi: "plaintext" }}>{res.raw}</div>
          <div className="label" style={{ margin: "12px 0 4px" }}>Final · cleanup {(res.llm_ms / 1000).toFixed(2)}s</div>
          <div dir="auto" style={{ fontSize: 16, whiteSpace: "pre-wrap", unicodeBidi: "plaintext" }}>{res.text}</div>
        </div>
      )}
    </Row>
  );
}
