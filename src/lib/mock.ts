// Sample data for previewing the UI in a normal browser (no Tauri backend).
import type { ChatTurn, HistoryItem, Meeting, SearchHit, Settings, Template } from "./api";
import { emitLocal } from "./events";

const now = Date.now();
const ago = (min: number) => new Date(now - min * 60_000).toISOString();

let settings: Settings = {
  dictate_binding: { kind: "mouse", code: 1, ctrl: false, shift: false, alt: false, win: false },
  dictate_mode: "both",
  fix_binding: { kind: "key", code: 0x20, ctrl: true, shift: true, alt: false, win: false },
  language: "auto",
  cleanup: true,
  app_styles: true,
  latin_tech_terms: true,
  save_audio: true,
  sounds: true,
  sound_volume: "medium",
  pill_position: "bottom",
  idle_dot: false,
  autostart: true,
  input_device: "",
  polish: "smart",
  whisper_model: "C:\\Users\\you\\AppData\\Local\\SedaModels\\ggml-large-v3-turbo-q5_0.bin",
  llm_server: "C:\\Users\\you\\AppData\\Local\\SedaModels\\llama\\llama-server.exe",
  llm_model: "C:\\Users\\you\\AppData\\Local\\SedaModels\\gemma-4-E4B-it-Q4_K_M.gguf",
  meeting_detect: "ask",
  user_name: "Alex",
  email: "",
  snippets: [],
  keep_meeting_audio: false,
  templates: [{
    id: "c_standup1", name: "Stand-up", about: "A short daily team stand-up.",
    sections: [
      { heading: "Done", hint: "finished since last time, by person" },
      { heading: "Doing", hint: "in progress now, by person" },
      { heading: "Blocked", hint: "what is stuck and what it waits on" },
      { heading: "Next steps", hint: "" },
    ],
  }],
  meeting_apps: ["teams", "zoom", "browser", "webex", "slack", "ringcentral", "chime", "3cx"],
  onboarded: !location.search.includes("setup"), // preview the setup flow with ?setup
  sync_enabled: false,
  sync_client_id: "",
};

let mockSyncStatus = {
  state: "disconnected" as const,
  connected: false,
  enabled: false,
  encrypted: false,
  unlocked: true,
  account_name: "",
  account_email: "",
  last_sync_ms: 0,
  error: "",
  has_builtin_client_id: false,
  client_id_configured: false,
};

const history: HistoryItem[] = [
  { id: 8, ts: ago(3), app: "Outlook", style: "email", raw: "hi jordan let's move the launch to thursday morning no wait make it friday at ten so qa has time to verify staging thanks", cleaned: "Hi Jordan,\n\nLet's move the launch to Friday at 10:00 so QA has time to verify staging.\n\nThanks", corrected: null, audio: "e.wav", secs: 5.4, asr_ms: 940, llm_ms: 1120 },
  { id: 7, ts: ago(12), app: "Teams", style: "chat", raw: "hola sofia confirmamos la reunion de presupuesto para el jueves a las diez gracias", cleaned: "Hola Sofía, confirmamos la reunión de presupuesto para el jueves a las diez. Gracias.", corrected: null, audio: "f.wav", secs: 4.1, asr_ms: 880, llm_ms: 910 },
  { id: 6, ts: ago(25), app: "Jira", style: "ticket", raw: "من دیپلوی را روی سرور استیجینگ انجام دادم و همه‌ی تزها پس شدم", cleaned: "من deploy رو روی سرور staging انجام دادم و همه‌ی تست‌ها pass شدن.", corrected: "من deploy رو روی سرور staging انجام دادم و همه‌ی تست‌ها pass شدن.", audio: "b.wav", secs: 4.2, asr_ms: 1090, llm_ms: 1320 },
  { id: 5, ts: ago(48), app: "Slack", style: "chat", raw: "bonjour claire on a finalise le devis client et les tests sont au vert", cleaned: "Bonjour Claire, on a finalisé le devis client et les tests sont au vert.", corrected: null, audio: "g.wav", secs: 3.8, asr_ms: 820, llm_ms: 870 },
  { id: 4, ts: ago(85), app: "Gmail", style: "email", raw: "تم تحديث التقرير المالي للربع الرابع ومراجعته مع الفريق", cleaned: "تم تحديث التقرير المالي للربع الرابع ومراجعته مع الفريق.", corrected: null, audio: "h.wav", secs: 4.5, asr_ms: 960, llm_ms: 990 },
  { id: 3, ts: ago(140), app: "VS Code", style: "ticket", raw: "migrate the node js worker to post gress before friday", cleaned: "Migrate the Node.js worker to Postgres before Friday.", corrected: "Migrate the Node.js worker to Postgres before Friday.", audio: "d.wav", secs: 3.1, asr_ms: 780, llm_ms: 850 },
];

const meetingNotes = "## Release\n- Release Thursday?\n- Release moves to Thursday; staging is green.\n## Budget\n- Budget -10%\n- Marketing budget is cut by 10% next quarter.\n## Decisions\n- Sam owns the release checklist.\n## Action items\n- [ ] Sam: send the updated proposal (Friday)\n- [ ] You: book the review meeting with Alex\n## Open questions\n- Do we need a second QA pass?";
const meetingSegs = [
  { who: "Them", start: 2, text: "سلام، خوبین؟ بریم سراغ ریلیز این هفته." },
  { who: "You", start: 9, text: "Staging is green, all tests passed. I think we can ship Thursday." },
  { who: "Them", start: 21, text: "Sounds good. Sam, can you own the release checklist?" },
  { who: "You", start: 30, text: "باشه، من جلسه‌ی ریویو رو با Alex می‌ذارم." },
];
// A Persian meeting (no personal names in Persian script), so RTL titles and snippets can be seen.
const faSegs = [
  { who: "Them", start: 4, text: "سلام، امروز درباره‌ی بودجه‌ی تبلیغات و تاریخ انتشار نسخه‌ی موبایل صحبت می‌کنیم." },
  { who: "You", start: 15, text: "بودجه‌ی تبلیغات ده درصد کم می‌شه، ولی تاریخ انتشار تغییر نمی‌کنه." },
  { who: "Them", start: 31, text: "پس Sam تا پنجشنبه گزارش تست‌ها رو می‌فرسته؟" },
  { who: "You", start: 40, text: "آره، و من فهرست کارهای انتشار رو به‌روز می‌کنم." },
];
const faNotes = "## بودجه\n- بودجه‌ی تبلیغات ده درصد کم می‌شود.\n## انتشار\n- تاریخ انتشار نسخه‌ی موبایل تغییر نمی‌کند.\n## Next steps\n- [ ] **گزارش تست‌ها را بفرست** (Sam)\n- [ ] **فهرست کارهای انتشار را به‌روز کن** (You)";
const meetings: Meeting[] = [
  { id: 2, ts: ago(30), secs: 1860, title: "Release plan and budget", people: "Sam | Jordan", cal: "Release plan", template: "", transcript: JSON.stringify(meetingSegs), notes: meetingNotes, my_notes: "# Release\n- release thursday?\n# Budget\n- budget -10%", chat: JSON.stringify([{ role: "you", text: "Who owns the release checklist?" }, { role: "ai", text: "Sam — she agreed at 0:21." }]) },
  { id: 4, ts: ago(60 * 5), secs: 1380, title: "Planificación de lanzamiento Q4 (ES)", people: "Sofía | Diego", cal: "Lanzamiento Q4", template: "", transcript: JSON.stringify([{ who: "Sofía", start: 4, text: "Revisemos la fecha de lanzamiento y el presupuesto." }]), notes: "## Lanzamiento\n- Confirmado para el 21 de noviembre sin tiempo de inactividad.\n## Next steps\n- [ ] **Enviar presupuesto final** (Sofía — miércoles)", my_notes: "", chat: "[]" },
  { id: 1, ts: ago(60 * 26), secs: 920, title: "Sync produit & roadmap (FR)", people: "Claire", cal: "", template: "", transcript: JSON.stringify(meetingSegs.slice(0, 2)), notes: "## Roadmap\n- Validation des tests de performance avant vendredi.", my_notes: "", chat: "[]" },
  { id: 3, ts: ago(60 * 24 * 3), secs: 2400, title: "بودجه‌ی تبلیغات و انتشار نسخه‌ی موبایل", people: "Sam | Alex", cal: "", template: "", transcript: JSON.stringify(faSegs), notes: faNotes, my_notes: "", chat: "[]" },
  { id: 5, ts: ago(60 * 24 * 4), secs: 1140, title: "Q4 予算とリリース確認 (JA)", people: "Kenji", cal: "", template: "", transcript: JSON.stringify([{ who: "Kenji", start: 5, text: "来週のリリース日程を確認しましょう。" }]), notes: "## リリース日程\n- 来週木曜日に本番公開予定。", my_notes: "", chat: "[]" },
];
/** The live recording's row id (apart from the finished meetings above, so a template pick while
 *  recording never touches them). */
const LIVE_ID = 4;
let liveTemplate = "";
let livePeople = "";
let liveSegs: { who: string; start: number; text: string }[] = [];
let meetingOn = false;
let meetingStarted = 0;
let askLog: ChatTurn[] = [];

const BUILTINS: Template[] = [
  { id: "auto", name: "Auto", about: "", sections: [], builtin: true },
  { id: "phone_call", name: "Phone call", about: "A phone call or quick voice call. Capture concrete facts, numbers, dates, agreements, and follow-ups cleanly.", builtin: true,
    sections: [{ heading: "Context", hint: "who was on the call, why they spoke, and any account, order, or reference details" }, { heading: "Key points", hint: "main facts, updates, numbers, dates, and details discussed, grouped with sub-bullets" }, { heading: "Outcomes & agreements", hint: "what was resolved, confirmed, or decided on the call" }, { heading: "Next steps", hint: "" }] },
  { id: "ticket", name: "Troubleshooting ticket", about: "A support or troubleshooting call. The notes are pasted into a ticket.", builtin: true,
    sections: [{ heading: "Problem", hint: "what is wrong" }, { heading: "What we tried", hint: "each real step, in order" }, { heading: "Solution", hint: "what fixed it, or what is still broken" }, { heading: "Next steps", hint: "" }] },
  { id: "one_on_one", name: "1:1", about: "A one-to-one between the user and one other person.", builtin: true,
    sections: [{ heading: "Updates", hint: "what each person reported since last time: progress, results, numbers" }, { heading: "Feedback", hint: "feedback given in either direction, with the example that was mentioned" }, { heading: "Blockers", hint: "what is in the way, and who can unblock it" }, { heading: "Decisions", hint: "" }, { heading: "Next steps", hint: "" }] },
  { id: "customer", name: "Customer call", about: "A call with a customer or a prospect.", builtin: true,
    sections: [{ heading: "Context", hint: "who they are, their company, what they use today" }, { heading: "Needs", hint: "what they want and why, in their words; numbers and deadlines" }, { heading: "Concerns", hint: "objections, risks, and competitors they mentioned" }, { heading: "Decisions", hint: "" }, { heading: "Next steps", hint: "" }] },
  { id: "interview", name: "Interview", about: "A job interview. The user is the interviewer unless the transcript shows otherwise.", builtin: true,
    sections: [{ heading: "Background", hint: "experience and current role, as the candidate described it" }, { heading: "Strengths", hint: "what they did well, each with the evidence from their answers" }, { heading: "Concerns", hint: "gaps or weak answers, each with the evidence" }, { heading: "Candidate's questions", hint: "what they asked and what they were told" }, { heading: "Next steps", hint: "" }] },
];

const EXPORT_DIR = "C:\\Users\\you\\Documents\\Seda\\Meetings";
const later = <T,>(ms: number, v: () => T) => new Promise<T>((res) => setTimeout(() => res(v()), ms));
const segsOf = (m: Meeting): { who: string; text: string }[] => { try { return JSON.parse(m.transcript || "[]"); } catch { return []; } };

/** Mock search: every word must appear somewhere in the meeting; the snippet comes from the first
 *  line holding the first word. (The core uses FTS5 with Persian folding; this is just enough to see rows.) */
function mockSearch(query: string): SearchHit[] {
  const words = query.toLowerCase().split(/\s+/).filter((w) => w.length > 1);
  if (!words.length) return [];
  const snip = (line: string, w: string): [string, string, string] | null => {
    const at = line.toLowerCase().indexOf(w);
    if (at < 0) return null;
    let a = at, b = at + w.length;
    while (a > 0 && !/\s/.test(line[a - 1])) a--;
    while (b < line.length && !/\s/.test(line[b])) b++;
    return [line.slice(Math.max(0, a - 60), a), line.slice(a, b), line.slice(b, b + 90)];
  };
  const hits: SearchHit[] = [];
  for (const m of meetings) {
    const said = segsOf(m).map((s) => `${s.who}: ${s.text}`);
    const notes = `${m.notes}\n${m.my_notes}`.split("\n").filter(Boolean);
    const all = [m.title, m.cal ?? "", m.people ?? "", ...notes, ...said].join("\n").toLowerCase();
    if (!words.every((w) => all.includes(w))) continue;
    const w = words[0];
    let hit: SearchHit | null = null;
    const t = snip(`${m.title} ${m.cal ?? ""}`, w);
    if (t) hit = { id: m.id, field: "title", snippet: t };
    else if ((m.people ?? "").toLowerCase().includes(w)) hit = { id: m.id, field: "people", snippet: ["", "", ""] };
    for (const l of notes) { if (hit) break; const s = snip(l.replace(/^[#\-*\s]+(\[[ x]\]\s*)?/i, ""), w); if (s) hit = { id: m.id, field: "notes", snippet: s }; }
    for (const l of said) { if (hit) break; const s = snip(l, w); if (s) hit = { id: m.id, field: "said", snippet: s }; }
    hits.push(hit ?? { id: m.id, field: "said", snippet: ["", "", ""] });
  }
  return hits;
}

export function mockInvoke(cmd: string, args: any): any {
  switch (cmd) {
    case "meeting_start": meetingOn = true; meetingStarted = Date.now(); liveTemplate = ""; livePeople = ""; liveSegs = meetingSegs.map((s) => ({ ...s })); setTimeout(() => emitLocal("meeting-state", true), 50); return;
    case "meeting_resume": meetingOn = true; meetingStarted = Date.now() - 1860_000; liveSegs = meetingSegs.map((s) => ({ ...s })); setTimeout(() => emitLocal("meeting-state", true), 50); return;
    case "meeting_stop": meetingOn = false; return 2;
    case "meeting_status": return { running: meetingOn, secs: (Date.now() - meetingStarted) / 1000, segments: meetingOn ? liveSegs : [], my_notes: "", title: "", people: meetingOn ? livePeople : "", id: meetingOn ? LIVE_ID : 0, template: meetingOn ? liveTemplate : "" };
    case "meeting_rename_speaker": {
      const clean = String(args?.name || "").trim();
      if (!clean) return Promise.reject("Speaker name cannot be empty.");
      const short = clean.split(/\s+/)[0] || clean;
      const from = args?.from || "*";
      livePeople = clean;
      liveSegs = liveSegs.map((s) => (s.who !== "You" && (from === "*" || s.who === from) ? { ...s, who: short } : s));
      emitLocal("meeting-named", { title: "", people: clean, who: short, replace_from: from, template: "" });
      return short;
    }
    case "meeting_set_people": {
      const m = meetings.find((x) => x.id === args?.id);
      if (!m) return Promise.reject("Meeting not found.");
      const list = String(args?.people || "").split(/[,|]/).map((s: string) => s.trim()).filter(Boolean);
      m.people = list.join(" | ");
      if (list.length === 1) {
        const short = list[0].split(/\s+/)[0] || list[0];
        const segs = segsOf(m).map((s) => (s.who !== "You" ? { ...s, who: short } : s));
        m.transcript = JSON.stringify(segs);
      }
      emitLocal("meetings-changed", null);
      return m.people;
    }
    // Like the core, every turn carries `sources` (empty for a single meeting); the answer here also edited the notes.
    case "meeting_ask": return later(700, () => [...JSON.parse(meetings[0].chat), { role: "you", text: args.question }, { role: "ai", text: "Mock answer: Sam sends the proposal by Friday.", edited: true }]
      .map((t: ChatTurn) => ({ ...t, sources: t.sources ?? [] })));
    case "meetings_search": return mockSearch(args.query);
    case "meetings_ask": {
      if (args.ids && args.ids.length === 0) return Promise.reject("There are no meetings to ask about yet.");
      // [1] and [2] cited, [3] read but not cited. A deleted meeting keeps its source (and a disabled button).
      const gone = (id: number, title: string, ts: string) => meetings.find((m) => m.id === id) ?? { id, title, ts };
      const read = [gone(2, "Release plan and budget", ago(30)), gone(1, "Weekly sync", ago(60 * 26)), gone(3, "بودجه‌ی تبلیغات و انتشار نسخه‌ی موبایل", ago(60 * 24 * 3))];
      const sources = read.map((m, i) => ({ n: i + 1, id: m.id, title: m.title, ts: m.ts, cited: i < 2 }));
      askLog = [...askLog, { role: "you" as const, text: args.question },
        { role: "ai" as const, text: "Sam owns the release checklist [1]. The budget cut was agreed a day earlier [2].", sources }].slice(-20);
      return later(900, () => [...askLog]);
    }
    case "meetings_ask_log": return [...askLog];
    case "meetings_ask_clear": askLog = []; return;
    case "meeting_templates": return [...BUILTINS, ...settings.templates.map((t) => ({ ...t, builtin: false }))];
    case "meeting_set_template": {
      if (args.id === LIVE_ID && meetingOn) { liveTemplate = args.template; return; }
      const m = meetings.find((x) => x.id === args.id);
      if (!m) return Promise.reject("No such meeting.");
      if ((m.template || "auto") === args.template) return;
      const { title, notes } = m;
      Object.assign(m, { template: args.template, title: "", notes: "" });
      emitLocal("meetings-changed", null);
      setTimeout(() => { Object.assign(m, { title, notes }); emitLocal("meetings-changed", null); }, 1500);
      return;
    }
    case "meeting_rebuild": return;
    case "meeting_copy": {
      const m = meetings.find((x) => x.id === args.id);
      if (!m) return Promise.reject("No such meeting.");
      const lines = segsOf(m).map((s) => `${s.who}: ${s.text}`).join("\n");
      const text = args.what === "transcript" ? lines : args.what === "mine" ? m.my_notes
        : args.what === "all" ? `# ${m.title}\n\n${m.notes}\n\n## Transcript\n\n${lines}` : `# ${m.title}\n\n${m.notes}`;
      // A preview tab may deny clipboard access; log instead so the "Copied" state can still be seen.
      return navigator.clipboard.writeText(text).catch(() => console.info("[mock] meeting_copy:", args.what, text));
    }
    case "meeting_export": return `${EXPORT_DIR}\\2026-11-11 0944 Release plan and budget.md`;
    case "meetings_export_all": return later(600, () => ({ count: meetings.length, dir: EXPORT_DIR }));
    case "exports_info": return { dir: EXPORT_DIR, cloud: false };
    case "open_exports_folder": return;
    case "call_apps": return [
      { id: "teams", name: "Microsoft Teams", installed: true },
      { id: "zoom", name: "Zoom", installed: true },
      { id: "browser", name: "Browser calls (Meet, Zoom, Teams…)", installed: true },
      { id: "webex", name: "Webex", installed: true },
      { id: "slack", name: "Slack", installed: true },
      { id: "ringcentral", name: "RingCentral", installed: true },
      { id: "chime", name: "Amazon Chime", installed: true },
      { id: "3cx", name: "3CX Phone", installed: true },
      { id: "8x8", name: "8x8 Work", installed: false },
      { id: "vonage", name: "Vonage", installed: false },
      { id: "dialpad", name: "Dialpad", installed: false },
      { id: "discord", name: "Discord", installed: true },
    ];
    case "app_version": return "0.4.21";
    case "is_store_build": return true;
    case "get_pill_state": return { state: settings.idle_dot ? "idle" : "hidden", app: "", message: "", shape: "dot", click_stop: false };
    case "autostart_blocked": return false;
    case "open_startup_settings": return;
    case "startup_state": return settings.autostart ? "enabled" : "disabled";
    case "set_store_startup": {
      settings = { ...settings, autostart: !!args?.enable };
      return settings.autostart ? "enabled" : "disabled";
    }
    case "update_status": case "update_check": return null;
    case "update_install": return;
    case "sync_status": return { ...mockSyncStatus, enabled: settings.sync_enabled, client_id_configured: !!settings.sync_client_id.trim() };
    case "sync_cancel_connect": return;
    case "sync_disconnect":
      settings = { ...settings, sync_enabled: false };
      mockSyncStatus = { ...mockSyncStatus, state: "disconnected", connected: false, enabled: false, account_name: "", account_email: "", last_sync_ms: 0, error: "" };
      return mockSyncStatus;
    case "sync_connect":
    case "sync_now":
    case "sync_set_passphrase":
    case "sync_unlock":
    case "sync_disable_encryption":
      return Promise.reject("OneDrive sync requires the desktop app.");
    case "call_start": case "call_dismiss": case "call_hide": case "call_open": return;
    case "meeting_save_notes": { const m = meetings.find((x) => x.id === args.id); if (m) { m.title = args.title; m.notes = args.notes; } return; }
    case "meeting_set_my_notes": case "meeting_clear_chat": return;
    case "meeting_update_my_notes": { const m = meetings.find((x) => x.id === args.id); if (m) m.my_notes = args.text; return; }
    case "meetings_list": return meetings.map((m) => ({ ...m, transcript: "", notes: "" }));
    case "meeting_get": { const m = meetings.find((x) => x.id === args.id); return m ? { ...m } : null; }
    case "meeting_delete": { const i = meetings.findIndex((x) => x.id === args.id); if (i >= 0) meetings.splice(i, 1); return; }
    case "meeting_renotes": return;
    case "get_settings": return settings;
    case "update_setting": settings = { ...settings, [args.key]: args.value }; return settings;
    case "get_status": return { asr: "ready", asr_error: null, asr_model: "Whisper Large v3 Turbo (multilingual)", asr_gpu: true, llm: "ready", llm_error: null, llm_model: "Gemma 4 E4B (local)" };
    case "history": return history;
    case "vocab_list": return ["Alex Morgan", "Sofía Alvarez", "Kenji Sato", "Kubernetes", "PostgreSQL", "Jira", "Node.js", "staging"];
    case "fixes_list": return [
      { wrong: "node js", right: "Node.js", hits: 14 },
      { wrong: "post gress", right: "Postgres", hits: 11 },
      { wrong: "تزها", right: "تست‌ها", hits: 9 },
      { wrong: "bison", right: "Python", hits: 6 },
      { wrong: "claud", right: "Claude", hits: 5 },
    ];
    case "training_stats": return { samples: 14, seconds: 13 * 60 + 20, total_dictations: 212 };
    case "correct_history": return [["Samh", "Sam"]];
    case "test_file": return { raw: "سلام امروز میخوام درباره برنامه هفته آینده با تیم صحبت کنم", text: "سلام، امروز می‌خوام درباره‌ی برنامه‌ی هفته‌ی آینده با تیم صحبت کنم.", asr_ms: 1230, llm_ms: 1400, secs: 6.3 };
    case "setup_info": {
      const item = (id: string, name: string, size_mb: number, state = "missing") =>
        ({ id, name, size_mb, state, path: `C:\\Users\\you\\AppData\\Local\\Seda\\models\\${id}` });
      const base = [item("speech", "Speech model (multilingual)", 548, "ready"), item("vad", "Voice detector", 1, "ready")];
      return {
        hardware: { gpu: "AMD Radeon(TM) Graphics", vram_gb: 3.2, ram_gb: 30.9, integrated: true, recommended: "full" },
        packs: {
          full: [...base, item("server", "AI engine (llama.cpp, GPU)", 35), item("llm", "Writing AI (Gemma 4 E4B)", 4600)],
          light: [...base, item("server", "AI engine (llama.cpp, GPU)", 35), item("llm", "Writing AI (Gemma 4 E2B, lighter)", 2900)],
          speech: base,
        },
        models_dir: "C:\\Users\\you\\AppData\\Local\\Seda\\models",
      };
    }
    case "list_mics": return ["Microphone Array (Realtek Audio)", "Headset (Jabra Evolve2)"];
    default: return null;
  }
}
