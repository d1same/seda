import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  for (let attempt = 0; ; attempt++) {
    try {
      return await tauriInvoke<T>(cmd, args);
    } catch (e) {
      if (attempt >= 40 || !String(e).includes("not managed")) throw e;
      await new Promise((r) => setTimeout(r, 200));
    }
  }
}

export function on<T = unknown>(event: string, fn: (payload: T) => void): () => void {
  if (!inTauri) return () => {};
  let unlisten: (() => void) | null = null;
  let dead = false;
  listen<T>(event, (e) => {
    if (!dead) fn(e.payload);
  })
    .then((u) => {
      if (dead) u();
      else unlisten = u;
    })
    .catch(() => {});
  return () => {
    dead = true;
    unlisten?.();
  };
}

export type TemplateSection = { heading: string; hint: string };
export type Template = { id: string; name: string; about: string; sections: TemplateSection[]; builtin?: boolean };

export type Settings = {
  language: string;
  speech_mode: string;
  user_name: string;
  cleanup: boolean;
  whisper_model: string;
  llm_model: string;
  default_template: string;
  auto_import_calls: boolean;
  onboarded: boolean;
  templates: Template[];
  sync_enabled: boolean;
  sync_client_id: string;
};

export type SyncStatus = {
  state: "disconnected" | "connecting" | "idle" | "syncing" | "needs_passphrase" | "auth_expired" | "error";
  connected: boolean;
  enabled: boolean;
  encrypted: boolean;
  unlocked: boolean;
  account_name: string;
  account_email: string;
  last_sync_ms: number;
  error: string;
  has_builtin_client_id: boolean;
  client_id_configured: boolean;
};

export type Status = { asr: string; asr_error: string | null; llm: string; llm_error: string | null };
export type Segment = { who: string; start: number; end?: number; text: string };
export type Meeting = {
  id: number; ts: string; secs: number; title: string; transcript: string;
  notes: string; my_notes: string; chat: string; people?: string; cal?: string; template: string;
};
export type Source = { n: number; id: number; title: string; ts: string; cited: boolean };
export type ChatTurn = { role: "you" | "ai"; text: string; edited?: boolean; sources?: Source[] };
export type SearchHit = { id: number; field: "title" | "people" | "notes" | "said"; snippet: [string, string, string] };
export type SetupItem = { id: string; name: string; size_mb: number; state: "ready" | "missing"; path: string };
export type SetupInfo = {
  hardware: { device: string; ram_gb: number; recommended: "light" | "full" | "speech" };
  packs: Record<"light" | "full" | "speech", SetupItem[]>;
  models_dir: string;
};
export type UpdateInfo = {
  current: string;
  latest: string;
  available: boolean;
  tag: string;
  name: string;
  notes: string;
  apk_url: string;
  size_bytes: number;
};

export const api = {
  initAndroid: (dataDir: string, nativeLibDir: string, ramGb: number, device: string, syncWrapKey?: string) =>
    invoke<Settings>("init_android", { dataDir, nativeLibDir, ramGb, device, syncWrapKey: syncWrapKey ?? null }),
  getSettings: () => invoke<Settings>("get_settings"),
  updateSetting: (key: keyof Settings, value: unknown) => invoke<Settings>("update_setting", { key, value }),
  getStatus: () => invoke<Status>("get_status"),
  reloadModels: () => invoke<void>("reload_models"),
  setupInfo: (language: string, speechMode?: string) => invoke<SetupInfo>("setup_info", { language, speechMode: speechMode ?? "" }),
  setupDownload: (pack: "light" | "full" | "speech") => invoke<void>("setup_download", { pack }),
  setupCancel: () => invoke<void>("setup_cancel"),
  importedSources: () => invoke<string[]>("imported_sources"),
  importAudioWav: (wavPath: string, title: string, myNotes: string, template: string, sourceKey: string, deleteWav: boolean) =>
    invoke<number>("import_audio_wav", { wavPath, title, myNotes, template, sourceKey, deleteWav }),
  meetingsList: () => invoke<Meeting[]>("meetings_list"),
  meetingGet: (id: number) => invoke<Meeting | null>("meeting_get", { id }),
  meetingDelete: (id: number) => invoke<void>("meeting_delete", { id }),
  meetingSaveNotes: (id: number, title: string, notes: string) => invoke<void>("meeting_save_notes", { id, title, notes }),
  meetingUpdateMyNotes: (id: number, text: string) => invoke<void>("meeting_update_my_notes", { id, text }),
  meetingRenotes: (id: number) => invoke<void>("meeting_renotes", { id }),
  meetingSplit: (id: number) => invoke<number[]>("meeting_split", { id }),
  meetingRebuild: (id: number) => invoke<void>("meeting_rebuild", { id }),
  meetingTemplates: () => invoke<Template[]>("meeting_templates"),
  meetingSetTemplate: (id: number, template: string) => invoke<void>("meeting_set_template", { id, template }),
  meetingExportText: (id: number, what: "notes" | "mine" | "transcript" | "all") => invoke<string>("meeting_export_text", { id, what }),
  meetingAsk: (id: number, question: string) => invoke<ChatTurn[]>("meeting_ask", { id, question }),
  meetingClearChat: (id: number) => invoke<void>("meeting_clear_chat", { id }),
  meetingsSearch: (query: string) => invoke<SearchHit[]>("meetings_search", { query }),
  meetingsAsk: (question: string, ids?: number[]) => invoke<ChatTurn[]>("meetings_ask", { question, ids: ids ?? null }),
  meetingsAskLog: () => invoke<ChatTurn[]>("meetings_ask_log"),
  meetingsAskClear: () => invoke<void>("meetings_ask_clear"),
  vocabList: () => invoke<string[]>("vocab_list"),
  vocabAdd: (term: string) => invoke<void>("vocab_add", { term }),
  vocabRemove: (term: string) => invoke<void>("vocab_remove", { term }),
  syncStatus: () => invoke<SyncStatus>("sync_status"),
  syncStartAuth: () => invoke<string>("sync_start_auth"),
  syncCompleteAuth: (code: string, state: string) => invoke<SyncStatus>("sync_complete_auth", { code, state }),
  syncDisconnect: () => invoke<SyncStatus>("sync_disconnect"),
  syncNow: () => invoke<SyncStatus>("sync_now"),
  syncSetPassphrase: (passphrase: string) => invoke<SyncStatus>("sync_set_passphrase", { passphrase }),
  syncUnlock: (passphrase: string) => invoke<SyncStatus>("sync_unlock", { passphrase }),
  syncDisableEncryption: () => invoke<SyncStatus>("sync_disable_encryption"),
  checkUpdate: () => invoke<UpdateInfo>("check_update"),
  downloadUpdate: (apkUrl: string) => invoke<string>("download_update", { apkUrl }),
  appVersion: () => invoke<string>("app_version"),
  diagnostics: () => invoke<string>("diagnostics"),
};
