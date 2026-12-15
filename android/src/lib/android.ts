/** Typed wrapper around Kotlin's `@JavascriptInterface` (`window.SedaAndroid`). */

export type AndroidEnv = {
  dataDir: string;
  cacheDir: string;
  nativeLibDir: string;
  ramGb: number;
  device: string;
  hasMicPerm: boolean;
  hasPhonePerm?: boolean;
  autoRecordCalls?: boolean;
  autoRecordVoip?: boolean;
  callFolder: string;
  syncWrapKey?: string;
};

export type OAuthCallback = {
  code: string;
  state: string;
  error: string;
  errorDescription: string;
};

export type PendingAutoRec = {
  path: string;
  peak: number;
  ts: number;
  label?: string;
};

export type PermissionStatus = {
  mic: boolean;
  phone: boolean;
  audio: boolean;
  notif: boolean;
  battery: boolean;
  accessibility: boolean;
  installUpdates: boolean;
};

export type DetectedCall = {
  key: string;
  name: string;
  uri: string;
  size: number;
  modifiedMs: number;
};

export type SharedAudio = {
  uri: string;
  name: string;
  key: string;
};

interface SedaAndroidBridge {
  getEnvJson(): string;
  getPermissionsJson(): string;
  requestPermissions(): void;
  grantNextMissing(): string;
  requestBatteryUnrestricted(): void;
  openUnknownSourcesSettings(): void;
  startRecording(): string;
  stopRecordingAsync(reqId: string): void;
  isRecording(): boolean;
  getRecordingStateJson(): string;
  setAutoRecordCalls(enabled: boolean): void;
  getAutoRecordCalls(): boolean;
  setAutoRecordVoip(enabled: boolean): void;
  getAutoRecordVoip(): boolean;
  startProcessing(text: string): void;
  updateProcessing(text: string): void;
  stopProcessing(): void;
  isAccessibilityEnabled(): boolean;
  openAccessibilitySettings(): void;
  openAppInfoSettings(): void;
  consumePendingAutoRec(): string;
  pickAudioFile(): void;
  pickCallFolder(): void;
  getCallFolderLabel(): string;
  scanCallRecordingsAsync(reqId: string): void;
  decodeAudioAsync(reqId: string, uriOrPath: string): void;
  consumePendingShare(): string;
  consumePendingOAuthCallback(): string;
  openExternalUrl(url: string): boolean;
  copyText(text: string): void;
  shareText(title: string, text: string): void;
  installApk(): string;
}

declare global {
  interface Window {
    SedaAndroid?: SedaAndroidBridge;
    __sedaBridgeResolve?: (reqId: string, ok: boolean, payload: string) => void;
  }
}

const pending = new Map<string, { resolve: (v: string) => void; reject: (e: Error) => void; timer: number }>();
let nextReq = 1;

window.__sedaBridgeResolve = (reqId: string, ok: boolean, payload: string) => {
  const entry = pending.get(reqId);
  if (!entry) return;
  window.clearTimeout(entry.timer);
  pending.delete(reqId);
  if (ok) entry.resolve(payload);
  else entry.reject(new Error(payload || "Android bridge error"));
};

function callAsync(invoke: (reqId: string) => void, timeoutMs = 30_000): Promise<string> {
  const id = `r${nextReq++}`;
  return new Promise((resolve, reject) => {
    const timer = window.setTimeout(() => {
      if (pending.delete(id)) {
        reject(new Error("Android bridge request timed out"));
      }
    }, timeoutMs);
    pending.set(id, { resolve, reject, timer });
    try {
      invoke(id);
    } catch (e) {
      window.clearTimeout(timer);
      pending.delete(id);
      reject(e instanceof Error ? e : new Error(String(e)));
    }
  });
}

export const hasAndroidBridge = () => typeof window !== "undefined" && !!window.SedaAndroid;

export const android = {
  getEnv(): AndroidEnv {
    const fallback: AndroidEnv = {
      dataDir: "",
      cacheDir: "",
      nativeLibDir: "",
      ramGb: 16,
      device: "Browser Preview",
      hasMicPerm: true,
      callFolder: "Sounds/CallRecord (auto)",
    };
    if (!window.SedaAndroid) return fallback;
    try {
      return JSON.parse(window.SedaAndroid.getEnvJson());
    } catch {
      return fallback;
    }
  },
  requestPermissions() {
    window.SedaAndroid?.requestPermissions();
  },
  getPermissions(): PermissionStatus {
    if (!window.SedaAndroid) {
      return { mic: true, phone: true, audio: true, notif: true, battery: true, accessibility: true, installUpdates: true };
    }
    try {
      return JSON.parse(window.SedaAndroid.getPermissionsJson());
    } catch {
      return { mic: false, phone: false, audio: false, notif: false, battery: false, accessibility: false, installUpdates: false };
    }
  },
  grantNextMissing(): string {
    return window.SedaAndroid?.grantNextMissing() ?? "all_done";
  },
  requestBatteryUnrestricted() {
    window.SedaAndroid?.requestBatteryUnrestricted();
  },
  openUnknownSourcesSettings() {
    window.SedaAndroid?.openUnknownSourcesSettings();
  },
  startRecording(): string {
    if (!window.SedaAndroid) return "ERR:Android recorder unavailable in browser";
    return window.SedaAndroid.startRecording();
  },
  stopRecording(): Promise<string> {
    if (!window.SedaAndroid) return Promise.reject(new Error("Android recorder unavailable"));
    return callAsync((id) => window.SedaAndroid!.stopRecordingAsync(id), 15_000);
  },
  getRecordingState(): { running: boolean; secs: number; level: number; peak: number; silenced: boolean } {
    if (!window.SedaAndroid) return { running: false, secs: 0, level: 0, peak: 0, silenced: false };
    try {
      const s = JSON.parse(window.SedaAndroid.getRecordingStateJson());
      return { running: !!s.running, secs: s.secs || 0, level: s.level || 0, peak: s.peak || 0, silenced: !!s.silenced };
    } catch {
      return { running: false, secs: 0, level: 0, peak: 0, silenced: false };
    }
  },
  setAutoRecordCalls(enabled: boolean) {
    window.SedaAndroid?.setAutoRecordCalls(enabled);
  },
  getAutoRecordCalls(): boolean {
    return window.SedaAndroid?.getAutoRecordCalls() ?? false;
  },
  setAutoRecordVoip(enabled: boolean) {
    window.SedaAndroid?.setAutoRecordVoip(enabled);
  },
  getAutoRecordVoip(): boolean {
    return window.SedaAndroid?.getAutoRecordVoip() ?? true;
  },
  startProcessing(text: string) {
    window.SedaAndroid?.startProcessing(text);
  },
  updateProcessing(text: string) {
    window.SedaAndroid?.updateProcessing(text);
  },
  stopProcessing() {
    window.SedaAndroid?.stopProcessing();
  },
  isAccessibilityEnabled(): boolean {
    return window.SedaAndroid?.isAccessibilityEnabled() ?? false;
  },
  openAccessibilitySettings() {
    window.SedaAndroid?.openAccessibilitySettings();
  },
  openAppInfoSettings() {
    window.SedaAndroid?.openAppInfoSettings();
  },
  consumePendingAutoRec(): PendingAutoRec | null {
    if (!window.SedaAndroid) return null;
    const raw = window.SedaAndroid.consumePendingAutoRec();
    if (!raw) return null;
    try { return JSON.parse(raw); } catch { return null; }
  },
  pickAudioFile() {
    window.SedaAndroid?.pickAudioFile();
  },
  pickCallFolder() {
    window.SedaAndroid?.pickCallFolder();
  },
  getCallFolderLabel(): string {
    return window.SedaAndroid?.getCallFolderLabel() ?? "Sounds/CallRecord (auto)";
  },
  async scanCallRecordings(): Promise<DetectedCall[]> {
    if (!window.SedaAndroid) return [];
    const raw = await callAsync((id) => window.SedaAndroid!.scanCallRecordingsAsync(id), 30_000);
    try {
      const parsed = JSON.parse(raw);
      return Array.isArray(parsed) ? parsed : [];
    } catch {
      return [];
    }
  },
  decodeAudio(uriOrPath: string): Promise<string> {
    if (!window.SedaAndroid) return Promise.reject(new Error("Android decoder unavailable"));
    return callAsync((id) => window.SedaAndroid!.decodeAudioAsync(id, uriOrPath), 180_000);
  },
  consumePendingShare(): SharedAudio | null {
    if (!window.SedaAndroid) return null;
    const raw = window.SedaAndroid.consumePendingShare();
    if (!raw) return null;
    try { return JSON.parse(raw); } catch { return null; }
  },
  consumePendingOAuthCallback(): OAuthCallback | null {
    if (!window.SedaAndroid) return null;
    const raw = window.SedaAndroid.consumePendingOAuthCallback();
    if (!raw) return null;
    try { return JSON.parse(raw); } catch { return null; }
  },
  openExternalUrl(url: string): boolean {
    if (window.SedaAndroid) return window.SedaAndroid.openExternalUrl(url);
    window.open(url, "_blank", "noopener,noreferrer");
    return true;
  },
  copyText(text: string) {
    if (window.SedaAndroid) window.SedaAndroid.copyText(text);
    else navigator.clipboard?.writeText(text).catch(() => {});
  },
  shareText(title: string, text: string) {
    if (window.SedaAndroid) window.SedaAndroid.shareText(title, text);
    else navigator.clipboard?.writeText(text).catch(() => {});
  },
  installApk(): string {
    if (!window.SedaAndroid) return "ERR:Android installer unavailable";
    return window.SedaAndroid.installApk();
  },
};
