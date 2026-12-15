import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, on, type Meeting, type Settings as SettingsType, type Status, type Template, type UpdateInfo } from "./lib/api";
import { android, type DetectedCall, type OAuthCallback, type SharedAudio } from "./lib/android";
import sedaLogo from "./assets/seda-icon.svg";
import Setup from "./views/Setup";
import Calls, { type ImportProg } from "./views/Calls";
import Recorder, { type RecorderDraft } from "./views/Recorder";
import AskAll from "./views/AskAll";
import Settings from "./views/Settings";

type Tab = "calls" | "record" | "ask" | "settings";

export default function App() {
  const [settings, setSettings] = useState<SettingsType | null>(null);
  const [status, setStatus] = useState<Status>({ asr: "loading", asr_error: null, llm: "loading", llm_error: null });
  const [templates, setTemplates] = useState<Template[]>([]);
  const [meetings, setMeetings] = useState<Meeting[]>([]);
  const [openId, setOpenId] = useState<number | null>(null);
  const [tab, setTab] = useState<Tab>("calls");
  const [showSetup, setShowSetup] = useState(false);
  const [callFolder, setCallFolder] = useState(android.getCallFolderLabel());
  const [detected, setDetected] = useState<DetectedCall[]>([]);
  const [scanning, setScanning] = useState(false);
  const [importingKey, setImportingKey] = useState<string | null>(null);
  const [progress, setProgress] = useState<ImportProg | null>(null);
  const [bannerErr, setBannerErr] = useState("");
  const [recActive, setRecActive] = useState(false);
  const [recorderDraft, setRecorderDraft] = useState<RecorderDraft>({ title: "", myNotes: "", template: "phone_call" });
  const [update, setUpdate] = useState<UpdateInfo | null>(null);
  const [updateDismissed, setUpdateDismissed] = useState(false);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [downloadingUpdate, setDownloadingUpdate] = useState(false);
  const [updateProg, setUpdateProg] = useState<{ done: number; total: number } | null>(null);
  const [updateMsg, setUpdateMsg] = useState("");

  const autoImportRan = useRef(false);
  const importingRef = useRef<string | null>(null);
  const shareQueueRef = useRef<SharedAudio[]>([]);
  const scanSeqRef = useRef(0);
  const settingsRef = useRef<SettingsType | null>(null);
  const statusRef = useRef<Status>(status);
  const progClearTimer = useRef<number | undefined>(undefined);

  settingsRef.current = settings;
  statusRef.current = status;

  const knownIds = useMemo(() => new Set(meetings.map((m) => m.id)), [meetings]);

  const checkForUpdates = useCallback(async (silent = false) => {
    setCheckingUpdate(true);
    if (!silent) setUpdateMsg("");
    try {
      const info = await api.checkUpdate();
      setUpdate(info);
      if (info.available) {
        setUpdateDismissed(false);
      } else if (!silent) {
        setUpdateMsg(`You're on the latest version (v${info.current}).`);
      }
    } catch (e) {
      if (!silent) setUpdateMsg(`Update check failed: ${String(e)}`);
    } finally {
      setCheckingUpdate(false);
    }
  }, []);

  const installUpdate = useCallback(async () => {
    if (!update?.apk_url || downloadingUpdate) return;
    setDownloadingUpdate(true);
    setUpdateProg({ done: 0, total: update.size_bytes || 0 });
    setUpdateMsg("");
    try {
      await api.downloadUpdate(update.apk_url);
      const res = android.installApk();
      if (res === "PERMISSION") {
        setUpdateMsg("Allow Seda to install updates in Android Settings — the update will start automatically when you return.");
      } else if (res.startsWith("ERR:")) {
        setUpdateMsg(res.slice(4));
      } else {
        setUpdateMsg("Opening Android installer…");
      }
    } catch (e) {
      setUpdateMsg(`Download failed: ${String(e)}`);
    } finally {
      setDownloadingUpdate(false);
    }
  }, [update, downloadingUpdate]);

  const refreshMeetings = useCallback(async () => {
    try {
      setMeetings(await api.meetingsList());
    } catch {}
  }, []);

  const refreshTemplates = useCallback(async () => {
    try {
      setTemplates(await api.meetingTemplates());
    } catch {}
  }, []);

  const importUri = useCallback(
    async (uri: string, name: string, key: string) => {
      if (importingRef.current) {
        if (shareQueueRef.current.length < 16 && !shareQueueRef.current.some((q) => q.key === key)) {
          shareQueueRef.current.push({ uri, name, key });
        }
        return;
      }
      importingRef.current = key;
      setBannerErr("");
      setImportingKey(key);
      try {
        const wavPath = await android.decodeAudio(uri);
        const tpl = settingsRef.current?.default_template || "phone_call";
        const id = await api.importAudioWav(wavPath, name, "", tpl, key, true);
        setDetected((prev) => prev.filter((c) => c.key !== key));
        await refreshMeetings();
        setOpenId(id);
        setTab("calls");
      } catch (e) {
        setBannerErr(String(e));
      } finally {
        importingRef.current = null;
        setImportingKey(null);
        const next = shareQueueRef.current.shift();
        if (next) {
          void importUri(next.uri, next.name, next.key);
        }
      }
    },
    [refreshMeetings]
  );

  const scanCalls = useCallback(
    async (allowAutoImport = false, forceAuto = false) => {
      const seq = ++scanSeqRef.current;
      setScanning(true);
      try {
        const [found, already] = await Promise.all([
          android.scanCallRecordings(),
          api.importedSources(),
        ]);
        if (seq !== scanSeqRef.current) return;
        const imported = new Set(already);
        const fresh = found.filter((c) => !imported.has(c.key));
        setDetected(fresh);
        const curSettings = settingsRef.current;
        const curStatus = statusRef.current;
        const freshNativeCall = fresh.find((c) => Date.now() - c.modifiedMs < 120_000);
        if (allowAutoImport && curStatus.asr === "ready") {
          // Always drain Seda's own auto-recorded call WAVs FIRST so an external shared-storage
          // file can never preempt or starve Seda's own recorded call imports.
          let importedAnyAuto = false;
          for (let k = 0; k < 10; k++) {
            const autoRec = android.consumePendingAutoRec();
            if (!autoRec || !autoRec.path) break;
            importedAnyAuto = true;
            const label = autoRec.label?.trim() || "Phone call";
            const title = `${label} ${new Date(autoRec.ts || Date.now()).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`;
            const tpl = curSettings?.default_template || "phone_call";
            try {
              const id = await api.importAudioWav(autoRec.path, title, "", tpl, `auto:${autoRec.ts}:${k}`, true);
              await refreshMeetings();
              setOpenId(id);
              setTab("calls");
            } catch (e) {
              setBannerErr(`Couldn't import recorded call (${label}): ${String(e)}`);
            }
          }
          if (importedAnyAuto) return;
          // Only import OEM folder recordings automatically when Auto-import is enabled.
          if (curSettings?.auto_import_calls && freshNativeCall && (forceAuto || !autoImportRan.current)) {
            autoImportRan.current = true;
            await importUri(freshNativeCall.uri, freshNativeCall.name, freshNativeCall.key);
            return;
          }
          if (curSettings?.auto_import_calls && fresh.length > 0 && (forceAuto || !autoImportRan.current)) {
            autoImportRan.current = true;
            await importUri(fresh[0].uri, fresh[0].name, fresh[0].key);
          }
        }
      } catch {
        // Ignore scan failures on platforms without permission yet
      } finally {
        if (seq === scanSeqRef.current) setScanning(false);
      }
    },
    [importUri, refreshMeetings]
  );

  // Initial Android + Tauri bootstrap
  useEffect(() => {
    let alive = true;
    (async () => {
      try {
        const env = android.getEnv();
        setCallFolder(env.callFolder);
        const s = await api.initAndroid(env.dataDir, env.nativeLibDir, env.ramGb, env.device, env.syncWrapKey);
        if (!alive) return;
        setSettings(s);
        // Complete any cold-start OneDrive OAuth redirect delivered while the WebView was evicted.
        const pendingOAuth = android.consumePendingOAuthCallback();
        if (pendingOAuth) {
          if (pendingOAuth.error) {
            setBannerErr(`OneDrive sign-in failed: ${pendingOAuth.errorDescription || pendingOAuth.error}`);
          } else if (pendingOAuth.code && pendingOAuth.state) {
            api.syncCompleteAuth(pendingOAuth.code, pendingOAuth.state).catch((e) => {
              if (alive) setBannerErr(`OneDrive sign-in failed: ${String(e)}`);
            });
          }
        }
        setRecorderDraft((d) => ({ ...d, template: s.default_template || "phone_call" }));
        setShowSetup(!s.onboarded);
        const [st, tpls, list] = await Promise.all([
          api.getStatus(),
          api.meetingTemplates(),
          api.meetingsList(),
        ]);
        if (!alive) return;
        setStatus(st);
        setTemplates(tpls);
        setMeetings(list);
      } catch (e) {
        if (alive) setBannerErr(String(e));
      }
    })();
    return () => { alive = false; };
  }, []);

  // Tauri backend events
  useEffect(() => {
    const u1 = on<Status>("status", setStatus);
    const u2 = on("meetings-changed", () => { refreshMeetings(); });
    const u3 = on("settings-changed", () => {
      api.getSettings().then(setSettings).catch(() => {});
      refreshTemplates();
    });
    let procActive = false;
    const u4 = on<ImportProg>("import-progress", (p) => {
      setProgress(p);
      if (p.stage === "transcribing") {
        const lines = p.segs ? ` · ${p.segs} lines` : "";
        const msg = p.pct > 0 ? `Transcribing… ${p.pct}%${lines}` : "Transcribing call…";
        if (!procActive) {
          procActive = true;
          android.startProcessing(msg);
        } else {
          android.updateProcessing(msg);
        }
      } else if (p.stage === "notes") {
        if (!procActive) {
          procActive = true;
          android.startProcessing("Writing notes…");
        } else {
          android.updateProcessing("Writing notes…");
        }
      } else if (p.stage === "done") {
        if (procActive) {
          procActive = false;
          android.stopProcessing();
        }
        refreshMeetings();
        window.clearTimeout(progClearTimer.current);
        progClearTimer.current = window.setTimeout(
          () => setProgress((cur) => (cur?.id === p.id && cur.stage === "done" ? null : cur)),
          1500
        );
      }
    });
    const u5 = on<{ done: number; total: number }>("update-progress", setUpdateProg);
    return () => {
      window.clearTimeout(progClearTimer.current);
      u1(); u2(); u3(); u4(); u5();
    };
  }, [refreshMeetings, refreshTemplates]);

  // Silent background check for newer Android releases on launch
  useEffect(() => {
    const t = window.setTimeout(() => {
      checkForUpdates(true);
    }, 3500);
    return () => clearTimeout(t);
  }, [checkForUpdates]);

  // Pull fresh OneDrive changes when returning to the app (throttled to every 2 minutes).
  useEffect(() => {
    let lastKick = 0;
    const onVisible = () => {
      if (document.visibilityState !== "visible") return;
      if (!settingsRef.current?.sync_enabled) return;
      const now = Date.now();
      if (now - lastKick < 120_000) return;
      lastKick = now;
      api.syncNow().catch(() => {});
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, []);

  // Android native events (Share Sheet, File Picker, Folder Picker, Permissions)
  useEffect(() => {
    const onShared = (ev: Event) => {
      const detail = (ev as CustomEvent<SharedAudio>).detail;
      if (detail?.uri) {
        void importUri(detail.uri, detail.name || "Shared call", detail.key || `share:${Date.now()}`);
      }
    };
    const onFolder = (ev: Event) => {
      const detail = (ev as CustomEvent<{ label?: string }>).detail;
      setCallFolder(detail?.label || android.getCallFolderLabel());
      void scanCalls(false);
    };
    const onPerms = () => {
      void scanCalls(false);
    };
    const onCallEnded = () => {
      void scanCalls(true, true);
    };
    const onOAuth = (ev: Event) => {
      const cb = (ev as CustomEvent<OAuthCallback>).detail;
      if (!cb) return;
      if (cb.error) {
        setBannerErr(`OneDrive sign-in failed: ${cb.errorDescription || cb.error}`);
        return;
      }
      if (cb.code && cb.state) {
        api.syncCompleteAuth(cb.code, cb.state).catch((e) => {
          setBannerErr(`OneDrive sign-in failed: ${String(e)}`);
        });
      }
    };
    window.addEventListener("seda-shared-audio", onShared);
    window.addEventListener("seda-folder-picked", onFolder);
    window.addEventListener("seda-permissions", onPerms);
    window.addEventListener("seda-call-ended", onCallEnded);
    window.addEventListener("seda-oauth-callback", onOAuth);
    return () => {
      window.removeEventListener("seda-shared-audio", onShared);
      window.removeEventListener("seda-folder-picked", onFolder);
      window.removeEventListener("seda-permissions", onPerms);
      window.removeEventListener("seda-call-ended", onCallEnded);
      window.removeEventListener("seda-oauth-callback", onOAuth);
    };
  }, [importUri, scanCalls]);

  // Consume cold-start Share Sheet intent + scan call recordings once ASR is ready
  useEffect(() => {
    if (!settings?.onboarded || showSetup) return;
    if (status.asr === "ready") {
      const pending = android.consumePendingShare();
      if (pending?.uri) {
        void importUri(pending.uri, pending.name, pending.key);
      } else {
        void scanCalls(true);
      }
    }
  }, [settings?.onboarded, showSetup, status.asr, importUri, scanCalls]);

  // Poll recording state lightly so the nav dot lights up when recording in background
  useEffect(() => {
    const sync = () => setRecActive(android.getRecordingState().running);
    sync();
    const id = window.setInterval(sync, 1500);
    return () => clearInterval(id);
  }, []);

  const updateSetting = useCallback(async (key: keyof SettingsType, value: unknown) => {
    try {
      const next = await api.updateSetting(key, value);
      setSettings(next);
      if (!next.onboarded) setShowSetup(true);
    } catch (e) {
      setBannerErr(String(e));
    }
  }, []);

  const handleSetupDone = useCallback(() => {
    setShowSetup(false);
    api.getSettings().then(setSettings).catch(() => {});
    refreshTemplates();
    void scanCalls(false);
  }, [refreshTemplates, scanCalls]);

  if (!settings) {
    return (
      <div className="app-shell" style={{ justifyContent: "center", alignItems: "center", padding: 24 }}>
        <div className="brand" style={{ marginBottom: 12 }}>
          <img className="brand-logo splash" src={sedaLogo} alt="Seda" />
        </div>
        {bannerErr ? <div className="err-box">{bannerErr}</div> : <div className="faint">Starting local engine…</div>}
      </div>
    );
  }

  const aiLamp =
    status.asr === "error" || status.llm === "error"
      ? "err"
      : status.asr === "loading" || status.llm === "loading"
        ? "busy"
        : status.asr === "ready"
          ? "ok"
          : "";

  const aiLabel =
    status.asr === "error"
      ? "Speech error"
      : status.llm === "error"
        ? "Notes AI error"
        : status.asr === "loading"
          ? "Loading speech…"
          : status.llm === "loading"
            ? "Loading notes AI…"
            : status.llm === "ready" || status.llm === "standby"
              ? "Private AI ready"
              : "Speech ready";

  // Allow leaving Setup if the user already has a usable speech model or was already onboarded.
  const canLeaveSetup = settings.onboarded || status.asr === "ready" || Boolean(settings.whisper_model);

  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="brand">
          <img className="brand-logo" src={sedaLogo} alt="Seda" />
          <span>Seda</span>
        </div>
        <button
          type="button"
          className="status-pill"
          onClick={() => {
            if (canLeaveSetup) {
              setShowSetup(false);
              setTab("settings");
            }
          }}
          title="AI Engine Status"
        >
          <span className={`lamp ${aiLamp}`} />
          <span>{aiLabel}</span>
        </button>
      </header>

      {update?.available && !updateDismissed && (
        <div style={{ padding: "8px 14px 0" }}>
          <div className="detected-box" style={{ marginBottom: 0 }}>
            <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}>
              <div style={{ minWidth: 0 }}>
                <div className="kicker" style={{ color: "var(--accent)" }}>Update available · v{update.latest}</div>
                <div style={{ fontSize: 13, color: "var(--ink-2)" }}>
                  {downloadingUpdate && updateProg && updateProg.total > 0
                    ? `Downloading… ${Math.round((updateProg.done / updateProg.total) * 100)}%`
                    : updateMsg || "Tap to update Seda in-place without losing your calls."}
                </div>
              </div>
              <div style={{ display: "flex", gap: 6, flex: "none" }}>
                <button
                  type="button"
                  className="btn accent small"
                  disabled={downloadingUpdate}
                  onClick={installUpdate}
                >
                  {downloadingUpdate ? "Downloading…" : "Update"}
                </button>
                {!downloadingUpdate && (
                  <button type="button" className="btn ghost small" aria-label="Dismiss update banner" onClick={() => setUpdateDismissed(true)}>×</button>
                )}
              </div>
            </div>
            {downloadingUpdate && updateProg && updateProg.total > 0 && (
              <div className="prog-track">
                <div className="prog-fill" style={{ width: `${Math.min(100, Math.round((updateProg.done / updateProg.total) * 100))}%` }} />
              </div>
            )}
          </div>
        </div>
      )}

      {bannerErr && (
        <div style={{ padding: "8px 14px 0" }}>
          <div className="err-box" style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 0 }}>
            <span>{bannerErr}</span>
            <button type="button" className="btn ghost small" aria-label="Dismiss error" onClick={() => setBannerErr("")}>×</button>
          </div>
        </div>
      )}

      <main className="main-area">
        {showSetup ? (
          <Setup
            settings={settings}
            onUpdate={updateSetting}
            onBack={canLeaveSetup ? () => setShowSetup(false) : undefined}
            onDone={handleSetupDone}
          />
        ) : tab === "calls" ? (
          <Calls
            meetings={meetings}
            openId={openId}
            onOpen={setOpenId}
            templates={templates}
            detected={detected}
            scanning={scanning}
            importingKey={importingKey}
            progress={progress}
            onScan={() => scanCalls(false)}
            onImportDetected={(c) => importUri(c.uri, c.name, c.key)}
            onPickAudio={() => android.pickAudioFile()}
            llmReady={status.llm === "ready" || status.llm === "standby"}
            userName={settings.user_name}
          />
        ) : tab === "record" ? (
          <Recorder
            draft={recorderDraft}
            onDraftChange={(patch) => setRecorderDraft((d) => ({ ...d, ...patch }))}
            templates={templates}
            onCreated={(id) => {
              refreshMeetings();
              setOpenId(id);
              setTab("calls");
            }}
          />
        ) : tab === "ask" ? (
          <AskAll
            llmReady={status.llm === "ready" || status.llm === "standby"}
            callCount={meetings.length}
            knownIds={knownIds}
            onOpenCall={(id) => {
              setOpenId(id);
              setTab("calls");
            }}
          />
        ) : (
          <Settings
            settings={settings}
            status={status}
            templates={templates}
            callFolder={callFolder}
            onUpdate={updateSetting}
            onOpenSetup={() => setShowSetup(true)}
            update={update}
            checkingUpdate={checkingUpdate}
            downloadingUpdate={downloadingUpdate}
            updateProg={updateProg}
            updateMsg={updateMsg}
            onCheckUpdate={() => checkForUpdates(false)}
            onInstallUpdate={installUpdate}
          />
        )}
      </main>

      {!showSetup && (
        <nav className="bottom-nav" aria-label="Primary navigation">
          <button type="button" aria-current={tab === "calls" ? "page" : undefined} className={`nav-btn ${tab === "calls" ? "on" : ""}`} onClick={() => setTab("calls")}>
            <span className="nav-ico" aria-hidden="true">☰</span>
            <span>Calls</span>
          </button>
          <button
            type="button"
            aria-current={tab === "record" ? "page" : undefined}
            className={`nav-btn ${tab === "record" ? "on" : ""} ${recActive ? "rec-on" : ""}`}
            onClick={() => setTab("record")}
          >
            <span className="nav-ico" aria-hidden="true">{recActive ? "●" : "◉"}</span>
            <span>{recActive ? "Recording" : "Record"}</span>
          </button>
          <button type="button" aria-current={tab === "ask" ? "page" : undefined} className={`nav-btn ${tab === "ask" ? "on" : ""}`} onClick={() => setTab("ask")}>
            <span className="nav-ico" aria-hidden="true">✦</span>
            <span>Ask</span>
          </button>
          <button type="button" aria-current={tab === "settings" ? "page" : undefined} className={`nav-btn ${tab === "settings" ? "on" : ""}`} onClick={() => setTab("settings")}>
            <span className="nav-ico" aria-hidden="true">⚙</span>
            <span>Settings</span>
          </button>
        </nav>
      )}
    </div>
  );
}
