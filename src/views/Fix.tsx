import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, bindingShort, type Settings } from "../lib/api";
import { emitLocal, inTauri, on } from "../lib/events";
import { changeCount, diffWords } from "../lib/diff";
import { languageByCode } from "../lib/languages";
import Logo from "./Logo";
import "./fix.css";

const BASE_MODES: { id: string; label: string }[] = [
  { id: "grammar", label: "Fix grammar" },
  { id: "formal", label: "More formal" },
  { id: "friendly", label: "Friendlier" },
  { id: "shorter", label: "Shorter" },
  { id: "to_en", label: "→ English" },
];

const DEMO_IN = "hi sam, i has went to the meeting yesterday and we discuss about the budget, its was good but we needs more datas before friday.";
const DEMO_OUT: Record<string, string> = {
  grammar: "Hi Sam, I went to the meeting yesterday and we discussed the budget. It was good, but we need more data before Friday.",
  formal: "Hi Sam, I attended yesterday's meeting, where we discussed the budget. It went well, though we will need additional data before Friday.",
  friendly: "Hi Sam! I went to the meeting yesterday and we talked through the budget. It went well, we just need a bit more data before Friday.",
  shorter: "Hi Sam, yesterday's budget meeting went well, but we need more data by Friday.",
  to_fa: "سلام سم، دیروز به جلسه رفتم و درباره‌ی بودجه صحبت کردیم. خوب بود، ولی تا جمعه به داده‌های بیشتری نیاز داریم.",
  to_el: "Γεια σου Sam, πήγα στη συνάντηση χθες και συζητήσαμε τον προϋπολογισμό. Πήγε καλά, αλλά χρειαζόμαστε περισσότερα δεδομένα μέχρι την Παρασκευή.",
  to_zh: "你好 Sam，我昨天参加了会议，我们讨论了预算。进展不错，但周五前还需要更多数据。",
  to_es: "Hola Sam, fui a la reunión de ayer y hablamos del presupuesto. Estuvo bien, pero necesitamos más datos antes del viernes.",
  to_en: "Hi Sam, I went to the meeting yesterday and we discussed the budget. It was good, but we need more data before Friday.",
};

export default function Fix() {
  const [original, setOriginal] = useState("");
  const [mode, setMode] = useState("grammar");
  const modeRef = useRef("grammar");
  const genRef = useRef<number | null>(null);
  const copyTimer = useRef<number | undefined>(undefined);
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [showDiff, setShowDiff] = useState(true);
  const [copied, setCopied] = useState(false);
  const [settings, setSettings] = useState<Settings | null>(null);

  const modes = useMemo(() => {
    const code = settings?.language;
    const second = code && code !== "en" && code !== "auto" ? languageByCode(code) : languageByCode("es");
    return second ? [...BASE_MODES, { id: `to_${second.code}`, label: `→ ${second.native}` }] : BASE_MODES;
  }, [settings?.language]);

  useEffect(() => {
    document.documentElement.style.setProperty("color-scheme", "only light", "important");
    document.documentElement.style.background = "transparent";
    document.body.style.background = "transparent";
    const a = on<{ original: string; gen?: number }>("fix-open", (p) => {
      genRef.current = typeof p.gen === "number" ? p.gen : null;
      setOriginal(p.original);
      modeRef.current = "grammar";
      setMode("grammar");
      setResult(null);
      setError(null);
      setCopied(false);
      api.getSettings().then(setSettings).catch(() => {});
    });
    const b = on<{ mode: string; gen?: number; text?: string; error?: string }>("fix-result", (p) => {
      if (typeof p.gen === "number" && genRef.current !== null && p.gen !== genRef.current) return;
      if (p.mode !== modeRef.current) return;
      if (p.error) setError(p.error);
      else setResult(p.text ?? "");
    });
    let demoTimer: number | undefined;
    if (!inTauri) {
      // Browser preview with a sample sentence.
      emitLocal("fix-open", { original: DEMO_IN, gen: 1 });
      demoTimer = window.setTimeout(() => emitLocal("fix-result", { mode: "grammar", gen: 1, text: DEMO_OUT.grammar }), 1400);
    }
    return () => { a(); b(); clearTimeout(demoTimer); clearTimeout(copyTimer.current); };
  }, []);

  const run = (m: string) => {
    modeRef.current = m;
    setMode(m);
    setResult(null);
    setError(null);
    setCopied(false);
    if (inTauri) api.fixRewrite(m).catch((e) => setError(e instanceof Error ? e.message : String(e)));
    else setTimeout(() => emitLocal("fix-result", { mode: m, gen: genRef.current ?? undefined, text: DEMO_OUT[m] ?? DEMO_OUT.grammar }), 900);
  };

  const accept = useCallback(() => {
    if (!result) return;
    const text = result;
    setOriginal("");
    setResult(null);
    setError(null);
    api.fixAccept(text);
  }, [result]);
  const cancel = useCallback(() => {
    setOriginal("");
    setResult(null);
    setError(null);
    api.fixCancel();
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") cancel();
      if (e.key === "Enter" && !e.shiftKey) {
        const tag = (e.target as HTMLElement | null)?.tagName;
        if (tag === "BUTTON" || tag === "SELECT") return;
        e.preventDefault();
        accept();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [accept, cancel]);

  const pieces = useMemo(() => (result != null ? diffWords(original, result) : []), [original, result]);
  const changes = changeCount(pieces);
  const isTranslate = mode.startsWith("to_");

  return (
    <div className="fix-stage">
      <div className="fix-card">
        <header className="fix-head" data-tauri-drag-region>
          <div data-tauri-drag-region>
            <div className="kicker fix-kicker" data-tauri-drag-region>
              <Logo size={16} /> Seda · Fix my text
            </div>
            <div className="fix-title" data-tauri-drag-region>
              {result == null && !error ? "Reading your text…" : error ? "Couldn't rewrite" : changes === 0 && !isTranslate ? "Looks good already" : isTranslate ? "Translation" : `${changes} change${changes === 1 ? "" : "s"}`}
            </div>
          </div>
          {settings && <span className="keycap">{bindingShort(settings.fix_binding)}</span>}
        </header>

        <div className="fix-modes">
          {modes.map((m) => (
            <button key={m.id} className={m.id === mode ? "on" : ""} onClick={() => run(m.id)}>
              {m.label}
            </button>
          ))}
        </div>

        <div className="fix-body scroll">
          {error ? (
            <p className="fix-error">{error}</p>
          ) : result == null ? (
            <div className="fix-loading">
              <p dir="auto" className="fix-ghost">{original}</p>
              <span className="scanline" />
            </div>
          ) : showDiff && !isTranslate ? (
            <p dir="auto" className="fix-text">
              {pieces.map((p, i) => (
                p.kind === "del"
                  ? <del key={i} className="del">{p.text}</del>
                  : p.kind === "add"
                    ? <ins key={i} className="add">{p.text}</ins>
                    : <span key={i} className="same">{p.text}</span>
              ))}
            </p>
          ) : (
            <p dir="auto" className="fix-text">{result}</p>
          )}
        </div>

        <footer className="fix-foot">
          {!isTranslate && result != null && (
            <button type="button" role="switch" aria-checked={showDiff} className="fix-toggle" onClick={() => setShowDiff(!showDiff)}>
              <span className={`switch ${showDiff ? "on" : ""}`} aria-hidden="true" /> Show changes
            </button>
          )}
          <div className="spacer" />
          <button className="btn ghost" onClick={cancel}>Cancel <span className="keycap">Esc</span></button>
          <button className="btn" disabled={!result} onClick={() => { if (!result) return; navigator.clipboard.writeText(result).then(() => { setCopied(true); clearTimeout(copyTimer.current); copyTimer.current = window.setTimeout(() => setCopied(false), 1200); }).catch(() => {}); }}>{copied ? "Copied" : "Copy"}</button>
          <button className="btn accent" disabled={!result} onClick={accept}>Replace <span className="keycap dark">↵</span></button>
        </footer>
      </div>
    </div>
  );
}
