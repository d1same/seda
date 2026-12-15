import { useEffect, useLayoutEffect, useRef, useState, type PointerEvent } from "react";
import { api, type PillState } from "../lib/api";
import { emitLocal, inTauri, on } from "../lib/events";
import { playCue, type SoundVolume } from "../lib/sound";
import Logo from "./Logo";
import "./pill.css";

const LIVE_DEMO = [
  "Hi Sam,",
  "Hi Sam, I sent the report",
  "Hi Sam, I sent the report to Alex this morning",
  "Hi Sam, I sent the report to Alex this morning and he wants",
  "Hi Sam, I sent the report to Alex this morning and he wants the numbers by Thursday",
  "Hi Sam, I sent the report to Alex this morning and he wants the numbers by Thursday, so please take a look",
];

/** Browser preview: loop through every pill state with a fake voice level. */
function runDemo(): () => void {
  const timers: number[] = [];
  const intervals: number[] = [];
  let t = 0;
  const cycle = () => {
    emitLocal("pill", { state: "listening", app: "Outlook", message: "" });
    const start = performance.now();
    const meter = window.setInterval(() => {
      t += 1;
      const secs = (performance.now() - start) / 1000;
      const speech = Math.abs(Math.sin(t / 3)) * (0.4 + Math.random() * 0.6) * (Math.sin(t / 11) > -0.6 ? 1 : 0.1);
      emitLocal("level", { level: speech * 0.5, secs });
    }, 33);
    intervals.push(meter);
    timers.push(
      // Live words grow past the capsule's width, so the preview shows the tail-anchored caption.
      ...LIVE_DEMO.map((text, i) => window.setTimeout(() => emitLocal("live-text", text), 900 + i * 450)),
      window.setTimeout(() => { clearInterval(meter); emitLocal("pill", { state: "transcribing", app: "Outlook", message: "" }); }, 4400),
      window.setTimeout(() => emitLocal("pill", { state: "polishing", app: "Outlook", message: "Hi Sam, I sent the report." }), 5600),
      window.setTimeout(() => emitLocal("pill", { state: "done", app: "Outlook", message: "Hi Sam, I sent the report. Please take a look." }), 7200),
      window.setTimeout(() => emitLocal("pill", { state: "hidden", app: "", message: "" }), 9000),
      window.setTimeout(cycle, 9800),
    );
  };
  timers.push(window.setTimeout(cycle, 300));
  return () => { timers.forEach(clearTimeout); intervals.forEach(clearInterval); };
}

const BARS = 16;

const fmt = (s: number) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}`;

/** Clear status wording for every phase so you always know whether Seda is listening, transcribing, or done. */
const LABEL: Record<string, string> = {
  listening: "",
  transcribing: "Transcribing…",
  polishing: "Polishing…",
  done: "Pasted",
  empty: "Nothing heard",
  error: "Couldn't paste",
  cancelled: "Cancelled",
};

export default function Pill() {
  const [st, setSt] = useState<PillState>(() =>
    !inTauri && new URLSearchParams(location.search).get("demo") !== "1"
      ? { state: "idle", app: "", message: "", shape: "dot" }
      : { state: "hidden", app: "", message: "", shape: "pill" },
  );
  const [secs, setSecs] = useState(0);
  const [live, setLive] = useState("");
  const levels = useRef<number[]>(new Array(BARS).fill(0));
  const [, force] = useState(0);
  const sounds = useRef(true);
  const volume = useRef<SoundVolume>("medium");
  const phase = useRef(st.state);

  useEffect(() => {
    let alive = true;
    let gotPillEvent = false;
    const syncSounds = () => {
      api.getSettings().then((s) => {
        sounds.current = s.sounds;
        volume.current = (s.sound_volume as SoundVolume) || "medium";
      }).catch(() => {});
    };
    syncSounds();
    const unSettings = on("settings-changed", syncSounds);
    const un1 = on<PillState>("pill", (s) => {
      gotPillEvent = true;
      const prev = phase.current;
      phase.current = s.state;
      if (s.state === "listening") {
        if (prev !== "listening") {
          levels.current = new Array(BARS).fill(0);
          setSecs(0);
          setLive("");
          if (sounds.current) void playCue("start", volume.current);
        }
      } else if (s.state === "transcribing" && prev !== "transcribing" && sounds.current) {
        void playCue("stop", volume.current);
      } else if (s.state === "done" && prev !== "done" && sounds.current) {
        void playCue("done", volume.current);
      } else if ((s.state === "cancelled" || s.state === "empty" || s.state === "error") && prev !== s.state && sounds.current) {
        void playCue("error", volume.current);
      }
      setSt(s);
    });
    // Sync current backend pill state on mount so a slow cold boot or WebView reload never
    // leaves the idle circle or an active recording stuck in "hidden", without clobbering
    // any live event that already arrived.
    if (inTauri) {
      api.getPillState().then((cur) => {
        if (!alive || gotPillEvent) return;
        if (cur && cur.state) {
          phase.current = cur.state;
          setSt(cur);
        }
      }).catch(() => {});
    }
    const unLive = on<string>("live-text", (text) => {
      if (phase.current === "listening") setLive(text);
    });
    const un2 = on<{ level: number; secs: number }>("level", (p) => {
      const l = levels.current;
      l.shift();
      l.push(Math.min(1, Math.pow(p.level, 0.6)));
      setSecs(p.secs);
      force((x) => x + 1);
    });
    const stopDemo = !inTauri && new URLSearchParams(location.search).get("demo") === "1" ? runDemo() : () => {};
    return () => { alive = false; unSettings(); un1(); unLive(); un2(); stopDemo(); };
  }, []);

  // Browser preview has no microphone, so the clock runs on its own after a click.
  useEffect(() => {
    if (inTauri || st.state !== "listening") return;
    const start = performance.now();
    const id = window.setInterval(() => setSecs((performance.now() - start) / 1000), 200);
    return () => clearInterval(id);
  }, [st.state]);

  const s = st.state;
  const working = s === "transcribing" || s === "polishing";
  const showText = s === "done" || s === "empty" || s === "error" || s === "cancelled";
  const caption = showText
    ? st.message || LABEL[s]
    : s === "transcribing"
      ? st.message || LABEL.transcribing
      : s === "polishing"
        ? st.message || LABEL.polishing
        : s === "listening"
          ? live
          : "";
  const showCaption = caption.length > 0 && (showText || working || s === "listening");
  const lamp = s === "listening" ? "rec" : working ? "work" : s === "done" ? "ok" : s === "error" || s === "empty" ? "err" : "idle";

  // Tail-anchor the caption only when it overflows; a short one sits at the start, unfaded.
  const textRef = useRef<HTMLDivElement>(null);
  const [over, setOver] = useState(false);
  useLayoutEffect(() => {
    const measure = () => {
      const box = textRef.current;
      const span = box?.firstElementChild as HTMLElement | null;
      setOver(!!box && !!span && span.offsetWidth > box.clientWidth + 1);
    };
    measure();
    // The backend widens the window when words arrive.
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, [caption, showCaption]);
  const shape = st.shape ?? (s === "idle" ? "dot" : "pill");
  const dotShape = shape === "dot" && (s === "idle" || s === "listening");

  // The desktop icon's corners are clear. The browser preview paints a stand-in desktop
  // behind them; the real window leaves them transparent.
  useEffect(() => {
    const bg = !dotShape ? "" : inTauri ? "transparent" : "linear-gradient(160deg, #9bb8d4, #e7edf2 42%, #d5ddd0)";
    document.documentElement.style.setProperty("color-scheme", "only light", "important");
    for (const el of [document.documentElement, document.body, document.getElementById("root")]) {
      if (!el) continue;
      if (bg) el.style.setProperty("background", bg, "important");
      else el.style.removeProperty("background");
    }
  }, [dotShape]);

  function toggleDot() {
    if (inTauri) {
      api.dotClick().catch(() => {});
      return;
    }
    setSecs(0);
    setSt((cur) =>
      cur.state === "listening"
        ? { state: "idle", app: "", message: "", shape: "dot" }
        : { state: "listening", app: "Outlook", message: "", shape: "pill", click_stop: true },
    );
  }

  if (shape === "dot" && (s === "idle" || s === "listening")) {
    return (
      <div className="pill-stage in dot">
        <IdleCircle listening={s === "listening"} secs={secs} onToggle={toggleDot} />
      </div>
    );
  }

  function stopCapsule() {
    if (inTauri) {
      api.dotClick().catch(() => {});
      return;
    }
    setSecs(0);
    setSt({ state: "idle", app: "", message: "", shape: "dot", click_stop: false });
  }

  const stoppable = s === "listening" && !!st.click_stop;

  return (
    <div className={`pill-stage ${s === "hidden" ? "out" : "in"}`}>
      <div
        className={`pill ${s}${stoppable ? " stoppable" : ""}`}
        role={stoppable ? "button" : undefined}
        tabIndex={stoppable ? 0 : undefined}
        aria-label={stoppable ? "Stop and paste" : undefined}
        onClick={stoppable ? stopCapsule : undefined}
        onKeyDown={stoppable ? (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); stopCapsule(); } } : undefined}
      >
        <span className={`pill-logo ${lamp}`}><Logo size={18} pulse={lamp === "rec" || lamp === "work"} outline={false} /></span>
        {showCaption ? (
          <div key="text" ref={textRef} className={`pill-text${over ? " over" : ""}`} dir="auto" title={caption}>
            <span>{caption}</span>
          </div>
        ) : (
          <div key="meter" className={`meter ${working ? "frozen" : ""}`}>
            {levels.current.map((v, i) => (
              <i key={i} style={{ transform: `scaleY(${0.12 + v * 0.88})` }} />
            ))}
            {working && <span className="sweep" />}
          </div>
        )}
        {working && <span className="pill-working-bar" aria-hidden />}
        {s === "listening" && <span className="pill-time">{fmt(secs)}</span>}
        {stoppable && <span className="pill-stop" aria-hidden />}
      </div>
    </div>
  );
}

/** The on-screen circle. A short press starts or stops dictation. A drag moves it. */
function IdleCircle({ listening, secs, onToggle }: { listening: boolean; secs: number; onToggle: () => void }) {
  const ref = useRef<HTMLButtonElement>(null);
  const drag = useRef<{ sx: number; sy: number; ox: number; oy: number; left: number; top: number; moved: boolean; chain: Promise<void> } | null>(null);
  // A drag still ends with a click. Swallow that click so it does not also start dictation.
  const swallowClick = useRef(false);

  function down(e: PointerEvent<HTMLButtonElement>) {
    if (e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    const rect = e.currentTarget.getBoundingClientRect();
    drag.current = { sx: e.screenX, sy: e.screenY, ox: e.screenX, oy: e.screenY, left: rect.left, top: rect.top, moved: false, chain: Promise.resolve() };
  }

  function move(e: PointerEvent<HTMLButtonElement>) {
    const d = drag.current;
    if (!d) return;
    const dx = e.screenX - d.sx;
    const dy = e.screenY - d.sy;
    d.sx = e.screenX;
    d.sy = e.screenY;
    if ((e.screenX - d.ox) ** 2 + (e.screenY - d.oy) ** 2 > 25) d.moved = true;
    if (!d.moved || (dx === 0 && dy === 0)) return;
    if (inTauri) {
      d.chain = d.chain.then(() => api.dotNudge(dx, dy)).catch(() => {});
      return;
    }
    d.left += dx;
    d.top += dy;
    const el = ref.current;
    if (!el) return;
    el.style.position = "fixed";
    el.style.left = `${d.left}px`;
    el.style.top = `${d.top}px`;
  }

  function up(cancelled = false) {
    const d = drag.current;
    drag.current = null;
    if (!d) return;
    if (d.moved) {
      if (!cancelled) {
        swallowClick.current = true;
        // If the browser suppresses the trailing click after a drag, clear the flag on the
        // next tick so a subsequent genuine click is never swallowed.
        window.setTimeout(() => { swallowClick.current = false; }, 0);
      }
      if (inTauri) d.chain.then(() => api.dotSave()).catch(() => {});
    }
  }

  return (
    <button
      ref={ref}
      type="button"
      className={`idle-dot ${listening ? "rec" : ""}`}
      aria-pressed={listening}
      aria-label={listening ? "Stop dictation" : "Start dictation. Drag to move."}
      onPointerDown={down}
      onPointerMove={move}
      onPointerUp={() => up(false)}
      onPointerCancel={() => up(true)}
      onClick={() => {
        if (swallowClick.current) {
          swallowClick.current = false;
          return;
        }
        onToggle();
      }}
    >
      <Logo outline={false} fill plateOpacity={0.84} radius={360} />
      {listening && <span className="idle-time">{fmt(secs)}</span>}
    </button>
  );
}
