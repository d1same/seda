import { useCallback, useEffect, useRef, useState } from "react";
import { api, type Binding, type Settings, type Status } from "./api";
import { inTauri, on } from "./events";

export function useSettings() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const queue = useRef<Promise<unknown>>(Promise.resolve());
  const pending = useRef(0);
  const loadSeq = useRef(0);
  useEffect(() => {
    let alive = true;
    const load = () => {
      const seq = ++loadSeq.current;
      api.getSettings().then((next) => {
        if (!alive || seq !== loadSeq.current || pending.current > 0) return;
        setSettings(next);
      }).catch(() => {});
    };
    load();
    const off = on("settings-changed", load);
    return () => { alive = false; off(); };
  }, []);
  // Serialize updates through a promise queue so multi-field changes (like Writing AI Off -> Always
  // updating both `cleanup` and `polish`) never race or flash stale state.
  const update = useCallback(<K extends keyof Settings>(key: K, value: Settings[K]) => {
    pending.current += 1;
    setSettings((prev) => (prev ? { ...prev, [key]: value } : prev));
    const done = queue.current
      .then(() => api.updateSetting(key, value))
      .then((next) => {
        pending.current = Math.max(0, pending.current - 1);
        if (pending.current === 0) setSettings(next as Settings);
      })
      .catch(() => {
        pending.current = Math.max(0, pending.current - 1);
        if (pending.current === 0) return api.getSettings().then(setSettings).catch(() => {});
      });
    queue.current = done;
    return done;
  }, []);
  return { settings, update };
}

export function useStatus() {
  const [status, setStatus] = useState<Status>({ asr: "loading", asr_error: null, llm: "loading", llm_error: null });
  useEffect(() => {
    api.getStatus().then(setStatus);
    return on<Status>("status", setStatus);
  }, []);
  return status;
}

/** Re-runs `load` whenever a new dictation is saved. */
export function useOnHistory(load: () => void) {
  useEffect(() => {
    load();
    return on("history-changed", () => load());
  }, [load]);
}

/** DOM mouse buttons → Seda's binding codes (1 = back/X1, 2 = forward/X2, 3 = middle). */
const MOUSE_CODE: Record<number, number> = { 3: 1, 4: 2, 1: 3 };

/** Windows left/right modifier VK codes -> DOM KeyboardEvent.code (since DOM keyCode collapses to 16/17/18). */
const MOD_VK_CODE: Record<number, string> = {
  0xa0: "ShiftLeft",
  0xa1: "ShiftRight",
  0xa2: "ControlLeft",
  0xa3: "ControlRight",
  0xa4: "AltLeft",
  0xa5: "AltRight",
};

function matchesBindingKey(e: KeyboardEvent, code: number): boolean {
  const expectedCode = MOD_VK_CODE[code];
  if (expectedCode) return e.code === expectedCode || e.keyCode === code;
  return e.keyCode === code;
}

/** Windows doesn't call Seda's global keyboard/mouse hook while a Seda window has focus, so this
 *  window watches for the dictation shortcut itself and hands it to the same logic. */
export function useLocalShortcut(binding: Binding | undefined) {
  useEffect(() => {
    if (!binding || !inTauri) return;
    const b = binding;
    const keyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") { api.localHotkey("cancel"); return; }
      if (b.kind !== "key" || e.repeat || !matchesBindingKey(e, b.code)) return;
      const needCtrl = b.ctrl || b.code === 0xa2 || b.code === 0xa3;
      const needShift = b.shift || b.code === 0xa0 || b.code === 0xa1;
      const needAlt = b.alt || b.code === 0xa4 || b.code === 0xa5;
      if (e.ctrlKey !== needCtrl || e.shiftKey !== needShift || e.altKey !== needAlt || e.metaKey !== b.win) return;
      e.preventDefault();
      api.localHotkey("down");
    };
    const keyUp = (e: KeyboardEvent) => {
      if (b.kind === "key" && matchesBindingKey(e, b.code)) api.localHotkey("up");
    };
    const mouse = (down: boolean) => (e: MouseEvent) => {
      if (b.kind !== "mouse" || MOUSE_CODE[e.button] !== b.code) return;
      e.preventDefault();
      api.localHotkey(down ? "down" : "up");
    };
    const md = mouse(true), mu = mouse(false);
    window.addEventListener("keydown", keyDown);
    window.addEventListener("keyup", keyUp);
    window.addEventListener("mousedown", md);
    window.addEventListener("mouseup", mu);
    return () => {
      window.removeEventListener("keydown", keyDown);
      window.removeEventListener("keyup", keyUp);
      window.removeEventListener("mousedown", md);
      window.removeEventListener("mouseup", mu);
    };
  }, [binding?.kind, binding?.code, binding?.ctrl, binding?.shift, binding?.alt, binding?.win]); // eslint-disable-line react-hooks/exhaustive-deps
}
/** A small popover (a menu): closes on a click outside `wrap` and on Esc. By default Esc returns
 *  focus to `trigger`; pass `onEscape` to do something else (the notepad's slash menu puts the `/` back). */
export function usePopover<T extends HTMLElement = HTMLButtonElement>(onEscape?: () => void) {
  const [open, setOpen] = useState(false);
  const wrap = useRef<HTMLDivElement>(null);
  const trigger = useRef<T>(null);
  const esc = useRef(onEscape);
  esc.current = onEscape;
  useEffect(() => {
    if (!open) return;
    const down = (e: MouseEvent) => { if (!wrap.current?.contains(e.target as Node)) setOpen(false); };
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      setOpen(false);
      if (esc.current) esc.current(); else trigger.current?.focus();
    };
    document.addEventListener("mousedown", down);
    document.addEventListener("keydown", key);
    return () => { document.removeEventListener("mousedown", down); document.removeEventListener("keydown", key); };
  }, [open]);
  return { open, setOpen, wrap, trigger };
}
