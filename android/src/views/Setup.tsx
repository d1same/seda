import { useEffect, useRef, useState } from "react";
import { api, on, type Settings, type SetupInfo } from "../lib/api";
import { LANGUAGES } from "../lib/languages";
import { android } from "../lib/android";

type Progress = { id: string; done: number; total: number };

const fmtMb = (bytes: number) => `${(bytes / (1024 * 1024)).toFixed(0)} MB`;

export default function Setup({
  settings,
  onUpdate,
  onDone,
  onBack,
}: {
  settings: Settings;
  onUpdate: (key: keyof Settings, value: unknown) => Promise<void>;
  onDone: () => void;
  onBack?: () => void;
}) {
  const [info, setInfo] = useState<SetupInfo | null>(null);
  const [busy, setBusy] = useState(false);
  const [prog, setProg] = useState<Progress | null>(null);
  const [err, setErr] = useState("");
  const onDoneRef = useRef(onDone);
  onDoneRef.current = onDone;

  const speechMode = settings.speech_mode || "fast";
  const pack: "light" | "speech" = info?.hardware.recommended === "speech" ? "speech" : "light";

  useEffect(() => {
    let alive = true;
    api
      .setupInfo(settings.language, speechMode)
      .then((res) => {
        if (alive) setInfo(res);
      })
      .catch((e) => {
        if (alive) setErr(String(e));
      });
    return () => {
      alive = false;
    };
  }, [settings.language, speechMode]);

  useEffect(() => {
    const u1 = on<Progress>("setup-progress", setProg);
    const u2 = on<{ ok: boolean; error?: string }>("setup-done", (r) => {
      setBusy(false);
      if (r.ok) {
        onDoneRef.current();
      } else {
        setErr(r.error || "Download failed");
      }
    });
    return () => {
      u1();
      u2();
    };
  }, []);

  const start = async () => {
    if (!info || busy) return;
    setErr("");
    setProg(null);
    setBusy(true);
    try {
      const p = android.getPermissions();
      if (!p.mic || !p.phone || !p.audio || !p.notif) {
        android.requestPermissions();
      }
      await api.setupDownload(pack);
    } catch (e) {
      setBusy(false);
      setErr(String(e));
    }
  };

  const items = info?.packs[pack] ?? [];
  const missingMb = items.filter((i) => i.state === "missing").reduce((a, b) => a + b.size_mb, 0);
  const pct = prog && prog.total > 0 ? Math.min(100, Math.round((prog.done / prog.total) * 100)) : 0;
  const hasLegacyHeavy =
    settings.llm_model.includes("E4B") ||
    (speechMode === "fast" && settings.whisper_model.includes("turbo"));

  const dlLabel = !info
    ? "Checking device…"
    : missingMb <= 0
      ? "All set"
      : missingMb < 1000
        ? `~${missingMb} MB download`
        : `~${(missingMb / 1000).toFixed(1)} GB download`;

  return (
    <div className="scroll-pane">
      <div style={{ maxWidth: 480, margin: "0 auto" }}>
        {onBack && (
          <button
            type="button"
            className="btn small ghost"
            disabled={busy}
            onClick={onBack}
            style={{ marginBottom: 8, paddingLeft: 6 }}
          >
            ← Back
          </button>
        )}
        <div className="kicker">{onBack ? "AI setup" : "Welcome to Seda"}</div>
        <h1 style={{ margin: "6px 0 8px", fontSize: 24, letterSpacing: "-0.02em" }}>
          {onBack ? "Update on-device AI" : "Private call notes"}
        </h1>
        <p className="faint" style={{ marginTop: 0, lineHeight: 1.5 }}>
          {onBack
            ? hasLegacyHeavy
              ? "Downloads the fast compact phone bundle and automatically removes old larger models to save storage."
              : "Everything runs privately on your phone. Old unused model files are removed automatically."
            : "Record calls and get structured notes completely offline. One-time Wi-Fi download."}
        </p>

        <div className="card">
          <div className="set-title" style={{ marginBottom: 6 }}>Spoken language</div>
          <div className="set-help" style={{ marginBottom: 8 }}>
            Auto-detect works with 20+ languages out of the box.
          </div>
          <select
            className="field"
            aria-label="Spoken language"
            disabled={busy}
            value={settings.language}
            onChange={(e) => onUpdate("language", e.target.value)}
          >
            {LANGUAGES.map((l) => (
              <option key={l.code} value={l.code}>{l.native === l.name ? l.name : `${l.native} — ${l.name}`}</option>
            ))}
          </select>
        </div>

        <div className="card">
          <div className="set-title" style={{ marginBottom: 8 }}>Included (runs 100% offline)</div>
          <div style={{ display: "flex", flexDirection: "column", gap: 6, fontSize: 13.5, color: "var(--ink-2)" }}>
            <div>• Fast on-device speech transcription ({speechMode === "accurate" ? "548 MB high accuracy" : "181 MB"})</div>
            {pack === "light" && <div>• Private AI call notes, action items &amp; Q&amp;A (~2.9 GB)</div>}
            <div>• Zero cloud upload — your audio never leaves your phone</div>
          </div>
        </div>

        {err && <div className="err-box">{err}</div>}

        {busy ? (
          <div className="card">
            <div style={{ display: "flex", justifyContent: "space-between", fontSize: 13 }}>
              <span>Downloading {prog?.id === "llm" ? "Notes AI" : prog?.id === "speech" ? "Speech AI" : "models"}…</span>
              <span className="kicker">{prog && prog.total > 0 ? `${fmtMb(prog.done)} / ${fmtMb(prog.total)} (${pct}%)` : "Connecting…"}</span>
            </div>
            <div className="prog-track">
              <div className="prog-fill" style={{ width: `${pct}%` }} />
            </div>
            <div style={{ marginTop: 12, display: "flex", justifyContent: "flex-end" }}>
              <button type="button" className="btn small" onClick={() => api.setupCancel()}>Cancel</button>
            </div>
          </div>
        ) : (
          <div style={{ display: "flex", gap: 10, alignItems: "center", justifyContent: "space-between", marginTop: 12 }}>
            <span className="faint">{dlLabel}</span>
            <button type="button" className="btn accent" disabled={!info} onClick={start}>
              {!info ? "Checking…" : missingMb > 0 ? (hasLegacyHeavy ? "Switch & free space" : "Download & start") : "Continue"}
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
