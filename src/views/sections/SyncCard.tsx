import { useEffect, useState } from "react";
import { api, type Settings as S, type SyncStatus } from "../../lib/api";
import { on } from "../../lib/events";
import { Row, ToggleRow, type Update } from "./ui";

function formatSyncTime(ms: number): string {
  if (!ms) return "Never synced yet";
  const diff = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  if (diff < 45) return "Synced just now";
  if (diff < 3600) return `Synced ${Math.floor(diff / 60)}m ago`;
  return `Synced ${new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`;
}

export default function SyncCard({ settings, update }: { settings: S; update: Update }) {
  const [st, setSt] = useState<SyncStatus | null>(null);
  const [clientId, setClientId] = useState(settings.sync_client_id ?? "");
  const [showSetup, setShowSetup] = useState(false);
  const [showEncForm, setShowEncForm] = useState(false);
  const [confirmDisableEnc, setConfirmDisableEnc] = useState(false);
  const [pass, setPass] = useState("");
  const [pass2, setPass2] = useState("");
  const [unlockPass, setUnlockPass] = useState("");
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState("");
  const [err, setErr] = useState("");

  useEffect(() => {
    setClientId(settings.sync_client_id ?? "");
  }, [settings.sync_client_id]);

  useEffect(() => {
    let alive = true;
    api.syncStatus().then((s) => { if (alive) setSt(s); }).catch(() => {});
    const off = on<SyncStatus>("sync-status", (next) => {
      if (alive) setSt(next);
    });
    return () => {
      alive = false;
      off();
    };
  }, []);

  const saveClientId = () => {
    const trimmed = clientId.trim();
    if (trimmed !== (settings.sync_client_id ?? "")) {
      update("sync_client_id", trimmed);
    }
  };

  const connect = async () => {
    setErr("");
    setMsg("");
    setBusy(true);
    try {
      saveClientId();
      const next = await api.syncConnect();
      setSt(next);
      setMsg("OneDrive connected.");
    } catch (e) {
      const m = String(e);
      if (!m.toLowerCase().includes("cancelled")) setErr(m);
    } finally {
      setBusy(false);
    }
  };

  const syncNow = async () => {
    setErr("");
    setMsg("");
    setBusy(true);
    try {
      const next = await api.syncNow();
      setSt(next);
      setMsg("Sync complete.");
    } catch (e) {
      setErr(String(e));
    } finally {
      setBusy(false);
    }
  };

  const disconnect = async () => {
    setErr("");
    setMsg("");
    setBusy(true);
    try {
      const next = await api.syncDisconnect();
      setSt(next);
      setShowEncForm(false);
      setConfirmDisableEnc(false);
      setMsg("Disconnected. Your local notes stay on this PC.");
    } catch (e) {
      setErr(String(e));
    } finally {
      setBusy(false);
    }
  };

  const enableEncryption = async () => {
    setErr("");
    setMsg("");
    if (pass.length < 6) {
      setErr("Passphrase must be at least 6 characters.");
      return;
    }
    if (pass !== pass2) {
      setErr("Passphrases do not match.");
      return;
    }
    setBusy(true);
    try {
      const next = await api.syncSetPassphrase(pass);
      setSt(next);
      setPass("");
      setPass2("");
      setShowEncForm(false);
      setMsg("End-to-end encryption enabled and notes re-encrypted.");
    } catch (e) {
      setErr(String(e));
    } finally {
      setBusy(false);
    }
  };

  const unlock = async () => {
    setErr("");
    setMsg("");
    if (!unlockPass) return;
    setBusy(true);
    try {
      const next = await api.syncUnlock(unlockPass);
      setSt(next);
      setUnlockPass("");
      setMsg("Vault unlocked and synced.");
    } catch (e) {
      setErr(String(e));
    } finally {
      setBusy(false);
    }
  };

  const disableEncryption = async () => {
    setErr("");
    setMsg("");
    setBusy(true);
    try {
      const next = await api.syncDisableEncryption();
      setSt(next);
      setConfirmDisableEnc(false);
      setMsg("End-to-end encryption turned off.");
    } catch (e) {
      setErr(String(e));
    } finally {
      setBusy(false);
    }
  };

  const connected = !!st?.connected;
  const connecting = st?.state === "connecting";
  const syncing = st?.state === "syncing";
  const needsPass = st?.state === "needs_passphrase";
  const authExpired = st?.state === "auth_expired";
  const configured = !!st?.client_id_configured || !!clientId.trim();
  const setupVisible = showSetup || (!connected && !configured);

  const accountSummary = connected
    ? `${st?.account_name || "OneDrive"}${st?.account_email && st.account_email !== st.account_name ? ` (${st.account_email})` : ""} · ${
        syncing ? "Syncing…" : needsPass ? "Passphrase needed" : authExpired ? "Sign-in expired" : formatSyncTime(st?.last_sync_ms ?? 0)
      }`
    : "Sync meetings, transcripts, My notes, vocabulary, learned fixes, and custom templates via your OneDrive AppFolder. Audio files never leave this PC.";

  return (
    <>
      <Row title="OneDrive sync" help={accountSummary} top>
        <div style={{ display: "flex", flexDirection: "column", gap: 8, width: "100%" }}>
          <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
            {!connected ? (
              connecting ? (
                <>
                  <span className="faint">Finish sign-in in your browser…</span>
                  <button type="button" className="btn small" onClick={() => { api.syncCancelConnect().catch(() => {}); }}>Cancel</button>
                </>
              ) : (
                <button type="button" className="btn primary small" disabled={busy || !configured} onClick={connect}>
                  Connect OneDrive
                </button>
              )
            ) : (
              <>
                {authExpired ? (
                  <button type="button" className="btn primary small" disabled={busy} onClick={connect}>Sign in again</button>
                ) : (
                  <button type="button" className="btn small" disabled={busy || syncing || needsPass} onClick={syncNow}>
                    {syncing ? "Syncing…" : "Sync now"}
                  </button>
                )}
                <button type="button" className="btn ghost small" disabled={busy || syncing} onClick={disconnect}>
                  Disconnect
                </button>
              </>
            )}
            <button type="button" className="link" onClick={() => setShowSetup((v) => !v)}>
              {setupVisible ? "Hide app ID" : "App ID setup"}
            </button>
          </div>

          {needsPass && (
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center", padding: "8px 10px", borderRadius: 8, border: "1px solid var(--rule)" }}>
              <input
                type="password"
                className="field"
                style={{ width: 220 }}
                aria-label="Sync passphrase"
                placeholder="Enter sync passphrase…"
                value={unlockPass}
                onChange={(e) => setUnlockPass(e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && unlock()}
              />
              <button type="button" className="btn primary small" disabled={busy || !unlockPass} onClick={unlock}>
                Unlock & sync
              </button>
            </div>
          )}

          {setupVisible && (
            <div style={{ display: "flex", flexDirection: "column", gap: 6, padding: "10px 12px", borderRadius: 8, border: "1px solid var(--rule)" }}>
              <div className="faint" style={{ fontSize: 12, lineHeight: 1.45 }}>
                {st?.has_builtin_client_id
                  ? "Using Seda's built-in OneDrive Public Client ID. You can optionally override it with your own Entra ID Application (Client) ID:"
                  : "Register a free Public Client app in Microsoft Entra ID (Accounts in any org + personal Microsoft accounts, PKCE — no client secret) with redirect URIs http://localhost and seda://auth/onedrive:"}
              </div>
              <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
                <input
                  className="field mono"
                  style={{ width: 310 }}
                  dir="ltr"
                  aria-label="OneDrive Entra ID Client ID"
                  placeholder="xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx"
                  value={clientId}
                  onChange={(e) => setClientId(e.target.value)}
                  onBlur={saveClientId}
                  onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
                />
                <button type="button" className="btn small" onClick={saveClientId}>Save ID</button>
              </div>
            </div>
          )}

          {(err || st?.error) && <div className="error-text">{err || st?.error}</div>}
          {!err && !st?.error && msg && <div className="faint">{msg}</div>}
        </div>
      </Row>

      {connected && (
        <>
          <ToggleRow
            title="Auto-sync in background"
            help="Automatically syncs after meeting edits, vocabulary changes, and every 5 minutes when not recording."
            on={settings.sync_enabled}
            onChange={(v) => update("sync_enabled", v)}
          />
          <Row
            title="End-to-end encryption"
            help={
              st?.encrypted
                ? "Encrypted locally with AES-256-GCM before upload. OneDrive only sees ciphertext; if you forget your passphrase, cloud copies cannot be recovered."
                : "Optional. Encrypt synced JSON files locally with your passphrase (AES-256-GCM) before they reach OneDrive."
            }
            top
          >
            <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
              <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
                <span className="faint">{st?.encrypted ? (st.unlocked ? "On (AES-256-GCM)" : "On (locked)") : "Off (standard OneDrive encryption)"}</span>
                {!needsPass && (
                  <button type="button" className="btn small" disabled={busy || syncing} onClick={() => { setShowEncForm((v) => !v); setConfirmDisableEnc(false); }}>
                    {st?.encrypted ? "Change passphrase" : "Set passphrase"}
                  </button>
                )}
                {st?.encrypted && !needsPass && !confirmDisableEnc && (
                  <button type="button" className="btn ghost small" disabled={busy || syncing} onClick={() => setConfirmDisableEnc(true)}>
                    Turn off
                  </button>
                )}
                {confirmDisableEnc && (
                  <>
                    <button type="button" className="btn small" disabled={busy} onClick={disableEncryption}>Confirm turn off</button>
                    <button type="button" className="btn ghost small" onClick={() => setConfirmDisableEnc(false)}>Cancel</button>
                  </>
                )}
              </div>
              {showEncForm && (
                <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
                  <input
                    type="password"
                    className="field"
                    style={{ width: 190 }}
                    aria-label="New encryption passphrase"
                    placeholder="Passphrase (6+ chars)"
                    value={pass}
                    onChange={(e) => setPass(e.target.value)}
                  />
                  <input
                    type="password"
                    className="field"
                    style={{ width: 190 }}
                    aria-label="Confirm encryption passphrase"
                    placeholder="Confirm passphrase"
                    value={pass2}
                    onChange={(e) => setPass2(e.target.value)}
                    onKeyDown={(e) => e.key === "Enter" && enableEncryption()}
                  />
                  <button type="button" className="btn primary small" disabled={busy} onClick={enableEncryption}>
                    Encrypt & sync
                  </button>
                </div>
              )}
            </div>
          </Row>
        </>
      )}
    </>
  );
}
