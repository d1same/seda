import { useEffect, useState } from "react";
import { api, on, type Settings as SettingsType, type SyncStatus } from "../lib/api";
import { android } from "../lib/android";

function formatSyncTime(ms: number): string {
  if (!ms) return "Never synced yet";
  const diff = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  if (diff < 45) return "Synced just now";
  if (diff < 3600) return `Synced ${Math.floor(diff / 60)}m ago`;
  return `Synced ${new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`;
}

export default function SyncCard({
  settings,
  onUpdate,
}: {
  settings: SettingsType;
  onUpdate: (key: keyof SettingsType, value: unknown) => Promise<void>;
}) {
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

  const saveClientId = async () => {
    const trimmed = clientId.trim();
    if (trimmed !== (settings.sync_client_id ?? "")) {
      await onUpdate("sync_client_id", trimmed);
    }
  };

  const connect = async () => {
    setErr("");
    setMsg("");
    setBusy(true);
    try {
      await saveClientId();
      const url = await api.syncStartAuth();
      if (!android.openExternalUrl(url)) {
        setErr("Could not open browser for Microsoft sign-in.");
      } else {
        setMsg("Finish sign-in in your browser — you'll return to Seda automatically.");
      }
    } catch (e) {
      setErr(String(e));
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
      setMsg("Disconnected. Your calls stay on this phone.");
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
      setMsg("End-to-end encryption enabled.");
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
  const syncing = st?.state === "syncing";
  const needsPass = st?.state === "needs_passphrase";
  const authExpired = st?.state === "auth_expired";
  const configured = !!st?.client_id_configured || !!clientId.trim();
  const setupVisible = showSetup || (!connected && !configured);

  return (
    <>
      <div className="kicker" style={{ marginBottom: 8 }}>OneDrive Sync</div>
      <div className="card">
        <div className="set-row-col" style={{ paddingTop: 0, borderBottom: connected ? undefined : 0, paddingBottom: connected ? undefined : 0 }}>
          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}>
            <div style={{ minWidth: 0 }}>
              <div className="set-title">
                {connected ? (st?.account_name || "OneDrive connected") : "Sync notes across devices"}
              </div>
              <div className="set-help">
                {connected
                  ? `${st?.account_email && st.account_email !== st.account_name ? `${st.account_email} · ` : ""}${
                      syncing ? "Syncing…" : needsPass ? "Passphrase needed" : authExpired ? "Sign-in expired" : formatSyncTime(st?.last_sync_ms ?? 0)
                    }`
                  : "Syncs notes, transcripts, My notes, vocabulary, learned fixes, and custom templates via OneDrive AppFolder. Audio never leaves your device."}
              </div>
            </div>
            <span className={`lamp ${connected ? (syncing ? "busy" : needsPass || authExpired || st?.state === "error" ? "err" : "ok") : ""}`} style={{ flex: "none" }} />
          </div>

          <div style={{ display: "flex", gap: 8, flexWrap: "wrap", marginTop: 6 }}>
            {!connected ? (
              <button type="button" className="btn small primary" disabled={busy || !configured} onClick={connect}>
                Connect OneDrive
              </button>
            ) : (
              <>
                {authExpired ? (
                  <button type="button" className="btn small primary" disabled={busy} onClick={connect}>Sign in again</button>
                ) : (
                  <button type="button" className="btn small" disabled={busy || syncing || needsPass} onClick={syncNow}>
                    {syncing ? "Syncing…" : "Sync now"}
                  </button>
                )}
                <button type="button" className="btn small ghost" disabled={busy || syncing} onClick={disconnect}>
                  Disconnect
                </button>
              </>
            )}
            <button type="button" className="btn small ghost" onClick={() => setShowSetup((v) => !v)}>
              {setupVisible ? "Hide app ID" : "App ID"}
            </button>
          </div>

          {needsPass && (
            <div style={{ display: "flex", gap: 8, marginTop: 8 }}>
              <input
                type="password"
                className="field"
                aria-label="Sync passphrase"
                placeholder="Enter sync passphrase…"
                value={unlockPass}
                onChange={(e) => setUnlockPass(e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && unlock()}
              />
              <button type="button" className="btn small primary" disabled={busy || !unlockPass} onClick={unlock}>
                Unlock
              </button>
            </div>
          )}

          {setupVisible && (
            <div style={{ marginTop: 8, paddingTop: 8, borderTop: "1px solid var(--rule)", display: "flex", flexDirection: "column", gap: 6 }}>
              <div className="set-help">
                {st?.has_builtin_client_id
                  ? "Using Seda's built-in OneDrive Public Client ID. Override optionally:"
                  : "Enter your Microsoft Entra ID Public Client Application ID (PKCE, no secret; redirect URIs http://localhost and seda://auth/onedrive):"}
              </div>
              <div style={{ display: "flex", gap: 8 }}>
                <input
                  className="field"
                  dir="ltr"
                  aria-label="OneDrive Entra ID Client ID"
                  placeholder="xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx"
                  value={clientId}
                  onChange={(e) => setClientId(e.target.value)}
                  onBlur={() => { void saveClientId(); }}
                />
                <button type="button" className="btn small" onClick={() => { void saveClientId(); }}>Save</button>
              </div>
            </div>
          )}

          {(err || st?.error) && <div className="err-box" style={{ marginTop: 8, marginBottom: 0 }}>{err || st?.error}</div>}
          {!err && !st?.error && msg && <div className="set-help" style={{ marginTop: 6 }}>{msg}</div>}
        </div>

        {connected && (
          <>
            <div className="set-row">
              <div>
                <div className="set-title">Auto-sync</div>
                <div className="set-help">Sync automatically on launch and after saving notes.</div>
              </div>
              <input
                type="checkbox"
                aria-label="Auto-sync"
                checked={settings.sync_enabled}
                onChange={(e) => onUpdate("sync_enabled", e.target.checked)}
                style={{ width: 20, height: 20, accentColor: "var(--accent)" }}
              />
            </div>

            <div className="set-row-col" style={{ borderBottom: 0, paddingBottom: 0 }}>
              <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}>
                <div>
                  <div className="set-title">End-to-end encryption</div>
                  <div className="set-help">
                    {st?.encrypted
                      ? "AES-256-GCM before upload. OneDrive only stores ciphertext."
                      : "Optional passphrase encryption before uploading to OneDrive."}
                  </div>
                </div>
                {!needsPass && (
                  <button
                    type="button"
                    className="btn small"
                    disabled={busy || syncing}
                    onClick={() => { setShowEncForm((v) => !v); setConfirmDisableEnc(false); }}
                    style={{ flex: "none" }}
                  >
                    {st?.encrypted ? "Change" : "Enable"}
                  </button>
                )}
              </div>

              {st?.encrypted && !needsPass && (
                <div style={{ display: "flex", gap: 8, marginTop: 6 }}>
                  {!confirmDisableEnc ? (
                    <button type="button" className="btn small ghost" disabled={busy || syncing} onClick={() => setConfirmDisableEnc(true)}>
                      Turn off encryption
                    </button>
                  ) : (
                    <>
                      <button type="button" className="btn small" disabled={busy} onClick={disableEncryption}>Confirm turn off</button>
                      <button type="button" className="btn small ghost" onClick={() => setConfirmDisableEnc(false)}>Cancel</button>
                    </>
                  )}
                </div>
              )}

              {showEncForm && (
                <div style={{ display: "flex", flexDirection: "column", gap: 8, marginTop: 8 }}>
                  <input
                    type="password"
                    className="field"
                    aria-label="New encryption passphrase"
                    placeholder="Passphrase (at least 6 characters)"
                    value={pass}
                    onChange={(e) => setPass(e.target.value)}
                  />
                  <input
                    type="password"
                    className="field"
                    aria-label="Confirm encryption passphrase"
                    placeholder="Confirm passphrase"
                    value={pass2}
                    onChange={(e) => setPass2(e.target.value)}
                    onKeyDown={(e) => e.key === "Enter" && enableEncryption()}
                  />
                  <button type="button" className="btn small primary" disabled={busy} onClick={enableEncryption}>
                    Encrypt & sync
                  </button>
                </div>
              )}
            </div>
          </>
        )}
      </div>
    </>
  );
}
