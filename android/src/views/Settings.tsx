import { useEffect, useState } from "react";
import { api, on, type Settings as SettingsType, type Status, type Template, type UpdateInfo } from "../lib/api";
import { android, type PermissionStatus } from "../lib/android";
import { LANGUAGES } from "../lib/languages";
import SyncCard from "./SyncCard";

const lampClass = (s: string) =>
  s === "ready" || s === "standby" ? "ok" : s === "loading" ? "busy" : s === "error" ? "err" : "";

export default function Settings({
  settings,
  status,
  templates,
  callFolder,
  onUpdate,
  onOpenSetup,
  update,
  checkingUpdate,
  downloadingUpdate,
  updateProg,
  updateMsg,
  onCheckUpdate,
  onInstallUpdate,
}: {
  settings: SettingsType;
  status: Status;
  templates: Template[];
  callFolder: string;
  onUpdate: (key: keyof SettingsType, value: unknown) => Promise<void>;
  onOpenSetup: () => void;
  update: UpdateInfo | null;
  checkingUpdate: boolean;
  downloadingUpdate: boolean;
  updateProg: { done: number; total: number } | null;
  updateMsg: string;
  onCheckUpdate: () => void;
  onInstallUpdate: () => void;
}) {
  const [name, setName] = useState(settings.user_name);
  const [vocab, setVocab] = useState<string[]>([]);
  const [newWord, setNewWord] = useState("");
  const [autoRec, setAutoRec] = useState(() => android.getAutoRecordCalls());
  const [autoVoip, setAutoVoip] = useState(() => android.getAutoRecordVoip());
  const [perms, setPerms] = useState<PermissionStatus>(() => android.getPermissions());
  const [showAllPerms, setShowAllPerms] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [appVer, setAppVer] = useState("");
  const hasLegacyHeavy =
    settings.llm_model.includes("E4B") ||
    settings.whisper_model.includes("turbo");

  useEffect(() => {
    api.appVersion().then(setAppVer).catch(() => {});
  }, []);

  useEffect(() => {
    const refresh = () => {
      const p = android.getPermissions();
      setPerms(p);
      setAutoRec(android.getAutoRecordCalls());
      setAutoVoip(android.getAutoRecordVoip());
    };
    const onPerms = (ev: Event) => {
      const detail = (ev as CustomEvent<Partial<PermissionStatus>>).detail;
      if (detail && typeof detail.mic === "boolean") {
        setPerms(detail as PermissionStatus);
      } else {
        refresh();
      }
    };
    window.addEventListener("seda-permissions", onPerms);
    window.addEventListener("seda-a11y-changed", refresh);
    return () => {
      window.removeEventListener("seda-permissions", onPerms);
      window.removeEventListener("seda-a11y-changed", refresh);
    };
  }, []);

  const permRows: [string, string, boolean, () => void][] = [
    ["Microphone", "Record calls & meetings", perms.mic, () => android.requestPermissions()],
    ["Phone calls", "Detect when calls start & end", perms.phone, () => android.requestPermissions()],
    ["Audio files", "Import saved call recordings", perms.audio, () => android.requestPermissions()],
    ["Notifications", "Background recording & progress", perms.notif, () => android.requestPermissions()],
    ["Unrestricted battery", "Keep transcription fast with screen off", perms.battery, () => android.requestBatteryUnrestricted()],
    ["Call Helper", "Capture call audio on Android 10–15", perms.accessibility, () => android.openAccessibilitySettings()],
    ["App updates", "1-tap in-app updates", perms.installUpdates, () => android.openUnknownSourcesSettings()],
  ];

  const missingRows = permRows.filter((r) => !r[2]);
  const missingCount = missingRows.length;
  const visiblePermRows = showAllPerms ? permRows : missingRows;

  useEffect(() => {
    setName(settings.user_name);
  }, [settings.user_name]);

  useEffect(() => {
    const loadVocab = () => { api.vocabList().then(setVocab).catch(() => {}); };
    loadVocab();
    return on("vocab-changed", loadVocab);
  }, []);

  const addVocab = async () => {
    const terms = newWord
      .split(/[,،\n]/)
      .map((s) => s.trim())
      .filter(Boolean);
    if (terms.length === 0) return;
    for (const w of terms) {
      await api.vocabAdd(w).catch(() => {});
    }
    setNewWord("");
    api.vocabList().then(setVocab).catch(() => {});
  };

  const removeVocab = async (w: string) => {
    await api.vocabRemove(w).catch(() => {});
    api.vocabList().then(setVocab).catch(() => {});
  };

  const shareDiag = async () => {
    try {
      const diag = await api.diagnostics();
      android.shareText("Seda Diagnostics", diag);
    } catch {}
  };

  return (
    <div className="scroll-pane">
      <div style={{ maxWidth: 600, margin: "0 auto" }}>
        <div className="kicker" style={{ marginBottom: 8 }}>Calls</div>
        <div className="card">
          <div className="set-row" style={{ paddingTop: 0 }}>
            <div>
              <div className="set-title">Auto-record phone calls</div>
              <div className="set-help">Record cellular calls and write notes when you hang up.</div>
            </div>
            <input
              type="checkbox"
              aria-label="Auto-record phone calls"
              checked={autoRec}
              onChange={(e) => {
                const v = e.target.checked;
                setAutoRec(v);
                android.setAutoRecordCalls(v);
              }}
              style={{ width: 20, height: 20, accentColor: "var(--accent)" }}
            />
          </div>
          <div className="set-row">
            <div>
              <div className="set-title">Auto-record VoIP calls</div>
              <div className="set-help">WhatsApp, Telegram, Google Voice, Signal, Zoom & Teams.</div>
            </div>
            <input
              type="checkbox"
              aria-label="Auto-record VoIP calls"
              checked={autoVoip}
              onChange={(e) => {
                const v = e.target.checked;
                setAutoVoip(v);
                android.setAutoRecordVoip(v);
              }}
              style={{ width: 20, height: 20, accentColor: "var(--accent)" }}
            />
          </div>
          <div className="set-row">
            <div>
              <div className="set-title">Auto-import call recordings</div>
              <div className="set-help">Transcribe new files from {callFolder}.</div>
            </div>
            <input
              type="checkbox"
              aria-label="Auto-import call recordings"
              checked={settings.auto_import_calls}
              onChange={(e) => onUpdate("auto_import_calls", e.target.checked)}
              style={{ width: 20, height: 20, accentColor: "var(--accent)" }}
            />
          </div>
          <div className="set-row" style={{ borderBottom: 0, paddingBottom: 0 }}>
            <div>
              <div className="set-title">Call recordings folder</div>
              <div className="set-help">{callFolder}</div>
            </div>
            <button className="btn small" type="button" onClick={() => android.pickCallFolder()}>
              Change
            </button>
          </div>
        </div>

        <div className="kicker" style={{ marginBottom: 8 }}>Permissions</div>
        <div className="card">
          <div className="set-row" style={{ paddingTop: 0, borderBottom: 0, paddingBottom: 0 }}>
            <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
              <span className={`lamp ${missingCount === 0 ? "ok" : "err"}`} />
              <div>
                <div className="set-title">
                  {missingCount === 0 ? "All permissions ready" : `${7 - missingCount} of 7 ready`}
                </div>
                <div className="set-help">
                  {missingCount === 0
                    ? "Calls, background speed, and updates are enabled."
                    : "Tap Grant to enable the next missing permission."}
                </div>
              </div>
            </div>
            <div style={{ display: "flex", gap: 6, flex: "none" }}>
              {missingCount > 0 ? (
                <button className="btn small accent" type="button" onClick={() => android.grantNextMissing()}>
                  Grant
                </button>
              ) : (
                <button className="btn small ghost" type="button" onClick={() => setShowAllPerms((v) => !v)}>
                  {showAllPerms ? "Hide" : "Details"}
                </button>
              )}
            </div>
          </div>

          {visiblePermRows.length > 0 && (
            <div style={{ marginTop: 10, paddingTop: 10, borderTop: "1px solid var(--rule)", display: "flex", flexDirection: "column", gap: 8 }}>
              {visiblePermRows.map(([label, desc, ok, action]) => (
                <div key={label} style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10 }}>
                  <div style={{ display: "flex", alignItems: "center", gap: 8, minWidth: 0 }}>
                    <span className={`lamp ${ok ? "ok" : "err"}`} style={{ flex: "none" }} />
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontSize: 13.5, fontWeight: 500 }}>{label}</div>
                      <div className="set-help">{desc}</div>
                    </div>
                  </div>
                  {ok ? (
                    <span className="kicker" style={{ color: "var(--ok)", flex: "none" }}>Ready</span>
                  ) : (
                    <button className="btn small" type="button" onClick={action} style={{ flex: "none" }}>
                      Allow
                    </button>
                  )}
                </div>
              ))}
            </div>
          )}

          {!perms.accessibility && (
            <div style={{ marginTop: 10, paddingTop: 10, borderTop: "1px solid var(--rule)", fontSize: 12.5, color: "var(--ink-2)", lineHeight: 1.5 }}>
              <div style={{ marginBottom: 6 }}>
                <strong>To enable Call Helper:</strong> open <em>App Info</em> → tap <strong>⋮</strong> → <strong>Allow restricted settings</strong>, then turn ON <strong>Seda Call Recorder</strong> in <em>Accessibility</em>.
              </div>
              <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                <button className="btn small" type="button" onClick={() => android.openAppInfoSettings()}>
                  1. App Info
                </button>
                <button className="btn small accent" type="button" onClick={() => android.openAccessibilitySettings()}>
                  2. Accessibility
                </button>
              </div>
            </div>
          )}
        </div>

        <div className="kicker" style={{ marginBottom: 8 }}>Language & Notes</div>
        <div className="card">
          <div className="set-row-col" style={{ paddingTop: 0 }}>
            <div className="set-title">Spoken language</div>
            <div className="set-help">Auto-detect works with 20+ languages automatically.</div>
            <select
              className="field"
              aria-label="Spoken language"
              value={settings.language}
              onChange={(e) => onUpdate("language", e.target.value)}
            >
              {LANGUAGES.map((l) => (
                <option key={l.code} value={l.code}>{l.native === l.name ? l.name : `${l.native} — ${l.name}`}</option>
              ))}
            </select>
          </div>
          <div className="set-row-col">
            <div className="set-title">Default note template</div>
            <select
              className="field"
              aria-label="Default note template"
              value={settings.default_template || "auto"}
              onChange={(e) => onUpdate("default_template", e.target.value === "auto" ? "" : e.target.value)}
            >
              {(templates.length > 0 ? templates : [{ id: "auto", name: "Auto" }]).map((t) => (
                <option key={t.id} value={t.id}>{t.name}</option>
              ))}
            </select>
          </div>
          <div className="set-row-col" style={{ borderBottom: 0, paddingBottom: 0 }}>
            <div className="set-title">Your name</div>
            <input
              className="field"
              dir="auto"
              aria-label="Your name"
              value={name}
              placeholder="e.g. Alex"
              onChange={(e) => setName(e.target.value)}
              onBlur={() => {
                const next = name.trim();
                if (next !== settings.user_name) onUpdate("user_name", next);
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter") e.currentTarget.blur();
              }}
            />
          </div>
        </div>

        <div className="kicker" style={{ marginBottom: 8 }}>Vocabulary</div>
        <div className="card">
          <form
            style={{ display: "flex", gap: 8, marginBottom: vocab.length > 0 ? 10 : 0 }}
            onSubmit={(e) => {
              e.preventDefault();
              addVocab();
            }}
          >
            <input
              className="field"
              dir="auto"
              aria-label="Add vocabulary term"
              placeholder="Add name, company, or term…"
              value={newWord}
              onChange={(e) => setNewWord(e.target.value)}
            />
            <button className="btn small primary" type="submit">Add</button>
          </form>
          {vocab.length > 0 && (
            <div className="chips" style={{ marginBottom: 0 }}>
              {vocab.map((w) => (
                <button key={w} type="button" className="chip" onClick={() => removeVocab(w)} aria-label={`Remove ${w}`} title="Tap to remove">
                  <span dir="auto">{w}</span> ×
                </button>
              ))}
            </div>
          )}
        </div>

        <SyncCard settings={settings} onUpdate={onUpdate} />

        <div className="kicker" style={{ marginBottom: 8 }}>App</div>
        <div className="card">
          <div className="set-row" style={{ paddingTop: 0 }}>
            <div>
              <div className="set-title">On-device AI</div>
              <div className="set-help">
                Speech: {status.asr_error || status.asr} · Notes: {status.llm_error || (status.llm === "standby" ? "ready (on demand)" : status.llm)}
              </div>
            </div>
            <div style={{ display: "flex", gap: 6, alignItems: "center", flex: "none" }}>
              <span className={`lamp ${lampClass(status.asr)}`} />
              <span className={`lamp ${lampClass(status.llm)}`} />
            </div>
          </div>

          {hasLegacyHeavy && (
            <div className="set-row">
              <div>
                <div className="set-title">Switch to faster compact AI</div>
                <div className="set-help">Uses ~3.1 GB total, runs ~2× faster, and deletes your old larger model automatically.</div>
              </div>
              <button
                className="btn small accent"
                type="button"
                onClick={async () => {
                  if (settings.speech_mode !== "fast") {
                    await onUpdate("speech_mode", "fast");
                  }
                  onOpenSetup();
                }}
              >
                Optimize
              </button>
            </div>
          )}

          <div className="set-row">
            <div>
              <div className="set-title">Seda v{appVer || update?.current || "0.4.19"}</div>
              <div className="set-help">
                {update?.available
                  ? `v${update.latest} is ready to install`
                  : updateMsg || "Private, offline call & meeting notes."}
              </div>
            </div>
            {update?.available ? (
              <button
                className="btn accent small"
                type="button"
                disabled={downloadingUpdate}
                onClick={onInstallUpdate}
              >
                {downloadingUpdate ? "Downloading…" : `Update to v${update.latest}`}
              </button>
            ) : (
              <button
                className="btn small"
                type="button"
                disabled={checkingUpdate}
                onClick={onCheckUpdate}
              >
                {checkingUpdate ? "Checking…" : "Check updates"}
              </button>
            )}
          </div>
          {downloadingUpdate && updateProg && updateProg.total > 0 && (
            <div className="prog-track" style={{ marginTop: 10 }}>
              <div className="prog-fill" style={{ width: `${Math.min(100, Math.round((updateProg.done / updateProg.total) * 100))}%` }} />
            </div>
          )}
          {update?.available && updateMsg && (
            <div className="set-help" style={{ marginTop: 8 }}>{updateMsg}</div>
          )}

          <div className="set-row" style={{ borderBottom: 0, paddingBottom: 0 }}>
            <button
              className="btn small ghost"
              type="button"
              style={{ paddingLeft: 0 }}
              onClick={() => setShowAdvanced((v) => !v)}
            >
              {showAdvanced ? "Hide advanced ▴" : "Advanced ▾"}
            </button>
          </div>
          {showAdvanced && (
            <div style={{ marginTop: 10, paddingTop: 10, borderTop: "1px solid var(--rule)", display: "flex", flexDirection: "column", gap: 12 }}>
              <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10 }}>
                <div>
                  <div className="set-title">High-accuracy speech (548 MB)</div>
                  <div className="set-help">Best for Persian calls; slower on phone CPU than the 181 MB default.</div>
                </div>
                <input
                  type="checkbox"
                  aria-label="High-accuracy speech (548 MB)"
                  checked={settings.speech_mode === "accurate"}
                  onChange={(e) => onUpdate("speech_mode", e.target.checked ? "accurate" : "fast")}
                  style={{ width: 20, height: 20, accentColor: "var(--accent)", flex: "none" }}
                />
              </div>
              <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                <button className="btn small" type="button" onClick={onOpenSetup}>Re-run AI setup</button>
                <button className="btn small" type="button" onClick={() => api.reloadModels()}>Reload AI</button>
                <button className="btn small ghost" type="button" onClick={shareDiag}>Diagnostics</button>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
