import { useEffect, useState } from "react";
import { api, type CallApp, type ExportsInfo, type Settings as S, type Status } from "../../lib/api";
import { playCue, type SoundVolume } from "../../lib/sound";
import ShortcutPicker from "../ShortcutPicker";
import CopyDiagnostics from "../CopyDiagnostics";
import MicPicker from "../MicPicker";
import { LANGUAGES } from "../../lib/languages";
import type { SectionId } from "../Main";
import Engine from "./Engine";
import Training from "./Training";
import Templates from "./Templates";
import SyncCard from "./SyncCard";
import { Head, Row, Segmented, ToggleRow, type Update } from "./ui";

const MODE_HELP: Record<S["dictate_mode"], string> = {
  both: "Hold while you talk, or tap once to talk hands-free and tap again to finish.",
  hold: "Talk while holding. Let go to paste.",
  toggle: "Tap to start. Tap again to finish and paste.",
};

/** Which apps count as calls: installed ones first, with uninstalled apps neatly collapsible. */
function CallApps({ settings, update }: { settings: S; update: Update }) {
  const [apps, setApps] = useState<CallApp[]>([]);
  const [showAll, setShowAll] = useState(false);
  useEffect(() => { api.callApps().then((a) => setApps([...a].sort((x, y) => Number(y.installed) - Number(x.installed)))); }, []);
  const on = new Set(settings.meeting_apps);
  const toggle = (id: string) => update("meeting_apps", on.has(id) ? settings.meeting_apps.filter((a) => a !== id) : [...settings.meeting_apps, id]);
  const installed = apps.filter((a) => a.installed);
  const rest = apps.filter((a) => !a.installed);
  const visible = showAll || installed.length === 0 ? apps : installed;
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
      <div className="app-toggles">
        {visible.map((a) => (
          <button key={a.id} className={`app-toggle ${on.has(a.id) ? "on" : ""} ${a.installed ? "" : "missing"}`} onClick={() => toggle(a.id)} role="switch" aria-checked={on.has(a.id)}>
            <span className="tick" />
            {a.name}
            {!a.installed && <span className="faint"> · not found</span>}
          </button>
        ))}
      </div>
      {installed.length > 0 && rest.length > 0 && (
        <div>
          <button type="button" className="link" onClick={() => setShowAll(!showAll)}>
            {showAll ? "Hide apps not on this PC" : `Show ${rest.length} more supported apps`}
          </button>
        </div>
      )}
    </div>
  );
}

/** Current version, and a manual "Check for updates" (hidden in the Microsoft Store edition). */
function VersionRow() {
  const [version, setVersion] = useState("");
  const [isStore, setIsStore] = useState(false);
  const [state, setState] = useState("");
  const [checking, setChecking] = useState(false);
  useEffect(() => {
    api.appVersion().then(setVersion).catch(() => {});
    api.isStoreBuild().then(setIsStore).catch(() => {});
  }, []);
  const check = async () => {
    if (checking) return;
    setChecking(true);
    setState("Checking…");
    try {
      const u = await api.updateCheck();
      setState(u ? `Version ${u.version} is available — use the Update button in the sidebar.` : "You have the latest version.");
    } catch (e) { setState(`Couldn't check: ${e}`); }
    finally { setChecking(false); }
  };
  return (
    <Row title="Version" help={isStore ? "Updates are delivered automatically through the Microsoft Store." : state || "Checks for signed updates automatically."}>
      <span className="mono">{version}</span>
      {!isStore && <button className="btn small" disabled={checking} onClick={check}>{checking ? "Checking…" : "Check for updates"}</button>}
    </Row>
  );
}

/** Saved when you leave the field (not on every key). */
export function NameField({ settings, update, autoFocus }: { settings: S; update: Update; autoFocus?: boolean }) {
  const [v, setV] = useState(settings.user_name);
  useEffect(() => { setV(settings.user_name); }, [settings.user_name]);
  const save = () => { const next = v.trim(); if (next !== settings.user_name) update("user_name", next); };
  return <input className="field" style={{ width: 240 }} dir="auto" aria-label="Your name" placeholder="e.g. Alex" value={v} autoFocus={autoFocus} onChange={(e) => setV(e.target.value)} onBlur={save} onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()} />;
}

function EmailField({ settings, update }: { settings: S; update: Update }) {
  const [v, setV] = useState(settings.email);
  useEffect(() => { setV(settings.email); }, [settings.email]);
  const save = () => { const next = v.trim(); if (next !== settings.email) update("email", next); };
  return <input className="field" style={{ width: 240 }} dir="auto" aria-label="Your email" placeholder="you@company.com" value={v} onChange={(e) => setV(e.target.value)} onBlur={save} onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()} />;
}

function SnippetEditor({ settings, update }: { settings: S; update: Update }) {
  const [say, setSay] = useState("");
  const [paste, setPaste] = useState("");
  const add = () => {
    const phrase = say.trim();
    const text = paste.trim();
    if (!phrase || !text) return;
    const key = phrase.toLowerCase();
    const rest = settings.snippets.filter((x) => x.say.trim().toLowerCase() !== key);
    update("snippets", [...rest, { say: phrase, paste: text }]);
    setSay("");
    setPaste("");
  };
  return (
    <div className="snippet-editor">
      <div className="snippet-add">
        <input className="field" dir="auto" aria-label="Spoken phrase" placeholder="When you say…" value={say} onChange={(e) => setSay(e.target.value)} onKeyDown={(e) => e.key === "Enter" && add()} />
        <input className="field" dir="auto" aria-label="Pasted text" placeholder="Seda pastes…" value={paste} onChange={(e) => setPaste(e.target.value)} onKeyDown={(e) => e.key === "Enter" && add()} />
        <button className="btn small" type="button" onClick={add}>Add</button>
      </div>
      {settings.snippets.map((sn) => (
        <div key={`${sn.say}\0${sn.paste}`} className="snippet-row">
          <span className="say" dir="auto">{sn.say}</span>
          <span className="faint">→</span>
          <span className="paste" dir="auto">{sn.paste}</span>
          <button className="btn ghost small" type="button" onClick={() => update("snippets", settings.snippets.filter((x) => x !== sn))}>Remove</button>
        </div>
      ))}
    </div>
  );
}

/** Save every meeting as a Markdown file in a fixed folder (Documents\Seda\Meetings). */
function ExportRow() {
  const [info, setInfo] = useState<ExportsInfo | null>(null);
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState<number | null>(null);
  const [err, setErr] = useState("");
  useEffect(() => { api.exportsInfo().then(setInfo).catch(() => {}); }, []);
  const run = async () => {
    setBusy(true); setErr(""); setSaved(null);
    try { const r = await api.meetingsExportAll(); setSaved(r.count); } catch (e) { setErr(String(e)); }
    setBusy(false);
  };
  const help = (
    <>
      Saves every meeting as a Markdown file in <span className="path-inline" dir="ltr">{info?.dir ?? "Documents\\Seda\\Meetings"}</span>: notes, your notes and the transcript.
      {info?.cloud && " This folder is inside OneDrive, so the exported files sync to your OneDrive account."}
    </>
  );
  return (
    <Row title="Export meetings" help={help}>
      <button className="btn" disabled={busy} onClick={run}>{busy ? "Exporting…" : "Export all"}</button>
      {saved !== null && (
        <>
          <span className="faint">Saved {saved} meeting{saved === 1 ? "" : "s"}</span>
          <button className="link" onClick={() => { api.openExportsFolder().catch((e) => setErr(String(e))); }}>Open folder</button>
        </>
      )}
      {err && <div className="error-text ctl-line">{err}</div>}
    </Row>
  );
}

const DETECT_HELP: Record<S["meeting_detect"], string> = {
  ask: "When a call starts, a small card asks whether to take notes.",
  auto: "Every call is recorded and summarised automatically. Stops when the call ends.",
  off: "Start meetings yourself from the Meetings page.",
};

export default function Settings({ settings, update, status, go, startAdvanced }: { settings: S; update: Update; status: Status; go: (s: SectionId) => void; startAdvanced?: boolean }) {
  const [advanced, setAdvanced] = useState(!!startAdvanced);
  const [isStore, setIsStore] = useState(false);
  const [startupBlocked, setStartupBlocked] = useState(false);
  const [storeStartup, setStoreStartup] = useState<"enabled" | "disabled" | "disabled_by_user" | "unavailable">("unavailable");
  useEffect(() => { if (startAdvanced) setAdvanced(true); }, [startAdvanced]);
  useEffect(() => {
    const syncStartup = () => {
      api.isStoreBuild().then((store) => {
        setIsStore(store);
        if (store) {
          api.startupState().then(setStoreStartup).catch(() => {});
        } else {
          api.autostartBlocked().then(setStartupBlocked).catch(() => {});
        }
      }).catch(() => {});
    };
    syncStartup();
    window.addEventListener("focus", syncStartup);
    return () => window.removeEventListener("focus", syncStartup);
  }, []);

  return (
    <>
      <Head n="Settings" title="Settings" />

      <div className="group-label">Dictation</div>

      <Row title="Dictation shortcut" help="Any mouse button or key. Mouse 4 is the side “back” button.">
        <ShortcutPicker which="dictate" settings={settings} update={update} big />
      </Row>
      <Row title="How it works" help={MODE_HELP[settings.dictate_mode]}>
        <Segmented
          value={settings.dictate_mode}
          options={[["both", "Hold or tap"], ["hold", "Hold only"], ["toggle", "Tap to start / stop"]]}
          onChange={(v) => update("dictate_mode", v)}
        />
      </Row>
      <Row title="Microphone" help="Which mic Seda listens to.">
        <MicPicker settings={settings} update={update} />
      </Row>
      <Row title="Language" help="Pick your main language for highest accuracy, or Auto-detect for multilingual speech. Persian uses a dedicated fine-tuned model.">
        <select className="field" style={{ width: 280 }} aria-label="Language" value={settings.language} onChange={(e) => update("language", e.target.value)}>
          {LANGUAGES.map((l) => (
            <option key={l.code} value={l.code}>{l.native === l.name ? l.name : `${l.native} — ${l.name}`}</option>
          ))}
        </select>
      </Row>
      <Row
        title="Writing AI"
        help={
          !settings.cleanup ? "Off: pastes speech as heard. Fastest."
          : settings.polish === "always" ? "Polishes every dictation before pasting."
          : "Polishes only when you correct yourself, hesitate, or dictate a long email."
        }
      >
        <Segmented
          value={!settings.cleanup ? "off" : settings.polish === "always" ? "always" : "smart"}
          options={[["smart", "When needed"], ["always", "Always"], ["off", "Off"]]}
          onChange={(v) => {
            if (v === "off") update("cleanup", false);
            else { if (!settings.cleanup) update("cleanup", true); update("polish", v); }
          }}
        />
      </Row>
      <div className="group-label">Meetings</div>
      <Row title="When a call starts" help={DETECT_HELP[settings.meeting_detect]}>
        <Segmented
          value={settings.meeting_detect}
          options={[["ask", "Ask me"], ["auto", "Record automatically"], ["off", "Off"]]}
          onChange={(v) => update("meeting_detect", v)}
        />
      </Row>
      {settings.meeting_detect !== "off" && (
        <Row title="Call apps" help="Seda notices when one of these starts using your microphone." top>
          <CallApps settings={settings} update={update} />
        </Row>
      )}
      <Row title="Note templates" help="Sections Seda fills in when it writes the notes. Pick one during a meeting or afterwards." top>
        <Templates settings={settings} update={update} />
      </Row>

      <div className="group-label">Sync</div>
      <SyncCard settings={settings} update={update} />

      <div className="group-label">General</div>
      <Row title="Your name" help="Seda greets you, labels you in transcripts, and knows “Alex, can you…” in a meeting is a task for you.">
        <NameField settings={settings} update={update} />
      </Row>
      <Row title="Idle indicator" help="Hidden by default. The circle starts dictation on click and can be dragged anywhere.">
        <Segmented value={settings.idle_dot ? "dot" : "none"} options={[["none", "Nothing"], ["dot", "Circle"]]} onChange={(v) => update("idle_dot", v === "dot")} />
      </Row>
      <Row title="Fix selected text" help="Select text anywhere and press this to correct or rewrite it.">
        <ShortcutPicker which="fix" settings={settings} update={update} />
      </Row>
      <ToggleRow title="Sounds" help="Plays distinct chimes when recording starts, stops, finishes, or cancels." on={settings.sounds} onChange={(v) => { update("sounds", v); if (v) void playCue("start", settings.sound_volume ?? "medium"); }} />
      {settings.sounds && (
        <Row title="Sound volume" help="Adjust how loud the start, stop, and pasted chimes play.">
          <Segmented
            value={settings.sound_volume ?? "medium"}
            options={[["low", "Soft"], ["medium", "Medium"], ["high", "Loud"]]}
            onChange={(v) => {
              update("sound_volume", v);
              void playCue("start", v as SoundVolume);
            }}
          />
          <button type="button" className="btn small" onClick={() => void playCue("start", settings.sound_volume ?? "medium")}>Test</button>
        </Row>
      )}
      {isStore ? (
        <Row
          title="Start with Windows"
          help={
            storeStartup === "disabled_by_user"
              ? "Currently turned off in Windows Startup Apps. Click Open Windows Startup Apps to re-enable Seda there."
              : storeStartup === "unavailable"
                ? "Enable Seda in Windows Startup Apps so it opens quietly in the tray after a restart."
                : "Opens quietly in the tray after you restart so your shortcut always works."
          }
        >
          {storeStartup !== "unavailable" && (
            <button
              className={`switch ${storeStartup === "enabled" ? "on" : ""}`}
              role="switch"
              aria-label="Start with Windows"
              aria-checked={storeStartup === "enabled"}
              onClick={() => {
                if (storeStartup === "disabled_by_user") {
                  api.openStartupSettings().catch(() => {});
                  return;
                }
                const next = storeStartup !== "enabled";
                api.setStoreStartup(next).then(setStoreStartup).catch(() => {});
              }}
            />
          )}
          {(storeStartup === "disabled_by_user" || storeStartup === "unavailable") && (
            <button type="button" className="btn small" onClick={() => { api.openStartupSettings().catch(() => {}); }}>Open Windows Startup Apps</button>
          )}
        </Row>
      ) : (
        <Row
          title="Start with Windows"
          help={
            startupBlocked && settings.autostart
              ? "Windows Task Manager currently has Seda disabled at startup. Click Fix startup to re-enable it."
              : "Opens quietly in the tray after you restart so your shortcut always works."
          }
        >
          <button
            className={`switch ${settings.autostart ? "on" : ""}`}
            role="switch"
            aria-label="Start with Windows"
            aria-checked={settings.autostart}
            onClick={() => {
              const next = !settings.autostart;
              update("autostart", next);
              if (next) setStartupBlocked(false);
            }}
          />
          {startupBlocked && settings.autostart && (
            <button
              type="button"
              className="btn small"
              onClick={() => {
                update("autostart", true);
                setStartupBlocked(false);
              }}
            >
              Fix startup
            </button>
          )}
        </Row>
      )}
      <VersionRow />

      <button className="advanced-toggle" onClick={() => setAdvanced(!advanced)} aria-expanded={advanced}>
        <span className="kicker">Advanced</span>
        <span className="faint">{advanced ? "Hide" : "Show"}</span>
      </button>

      {advanced && (
        <div className="advanced">
          <ToggleRow
            title="Keep meeting recordings"
            help="Off: audio is transcribed live and never saved. On: saves meeting audio locally."
            on={settings.keep_meeting_audio}
            onChange={(v) => update("keep_meeting_audio", v)}
          />
          <ExportRow />
          <Row title="Your email" help={'Say "my email" and Seda pastes this address.'}>
            <EmailField settings={settings} update={update} />
          </Row>
          <Row title="Spoken snippets" help="Say the phrase, and Seda pastes the saved text." top>
            <SnippetEditor settings={settings} update={update} />
          </Row>
          <ToggleRow title="Match the app" help="Email layout in Outlook/Gmail, bullets in Jira, casual in Teams/Slack." on={settings.app_styles} onChange={(v) => update("app_styles", v)} />
          <ToggleRow title="English words in English letters" help="Keeps words like “deploy” in English letters instead of your language's script." on={settings.latin_tech_terms} onChange={(v) => update("latin_tech_terms", v)} />
          <div className="group-label">Accent & self-learning</div>
          <Training settings={settings} update={update} go={go} embedded />
          <div className="group-label">Engine</div>
          <Engine settings={settings} update={update} status={status} embedded />
          <Row title="Setup" help="Download models again, switch package, or re-test your microphone.">
            <button className="btn" onClick={() => update("onboarded", false)}>Run setup again</button>
          </Row>
          <Row title="Something not working?" help="Copies your hardware, model status and recent activity. Paste it to whoever is helping you.">
            <CopyDiagnostics />
          </Row>
        </div>
      )}
    </>
  );
}
