import { useEffect, useRef, useState } from "react";
import { api, type ChatTurn, type Source } from "../lib/api";
import { android } from "../lib/android";

function AnswerWithCitations({
  text,
  sources,
  knownIds,
  onOpenCall,
}: {
  text: string;
  sources: Source[];
  knownIds: Set<number>;
  onOpenCall: (id: number) => void;
}) {
  const byN = new Map(sources.map((s) => [s.n, s]));
  const parts = text.split(/(\[\d+\])/g);
  return (
    <div>
      <div dir="auto">
        {parts.map((part, i) => {
          const m = part.match(/^\[(\d+)\]$/);
          if (m) {
            const src = byN.get(Number(m[1]));
            if (src) {
              const exists = knownIds.has(src.id);
              return (
                <button
                  key={i}
                  type="button"
                  dir="ltr"
                  className="cite-btn"
                  disabled={!exists}
                  onClick={() => exists && onOpenCall(src.id)}
                  title={exists ? src.title : `${src.title} (deleted)`}
                >
                  [{src.n}]
                </button>
              );
            }
          }
          return <span key={i}>{part}</span>;
        })}
      </div>
      {sources.some((s) => s.cited) && (
        <div className="srcs">
          {sources.filter((s) => s.cited).map((s) => {
            const exists = knownIds.has(s.id);
            return (
              <button
                key={s.n}
                type="button"
                className="chip"
                disabled={!exists}
                style={exists ? undefined : { opacity: 0.55, cursor: "default" }}
                onClick={() => exists && onOpenCall(s.id)}
              >
                <span dir="ltr">[{s.n}]</span>{" "}
                <span dir="auto">{s.title}{exists ? "" : " (deleted)"}</span>
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

export default function AskAll({
  llmReady,
  callCount,
  knownIds,
  onOpenCall,
}: {
  llmReady: boolean;
  callCount: number;
  knownIds: Set<number>;
  onOpenCall: (id: number) => void;
}) {
  const [thread, setThread] = useState<ChatTurn[]>([]);
  const [input, setInput] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const [copiedIdx, setCopiedIdx] = useState<number | null>(null);
  const endRef = useRef<HTMLDivElement | null>(null);
  const genRef = useRef(0);
  const copyTimer = useRef<number | undefined>(undefined);

  useEffect(() => {
    let alive = true;
    api.meetingsAskLog().then((t) => { if (alive) setThread(t); }).catch(() => {});
    return () => {
      alive = false;
      window.clearTimeout(copyTimer.current);
    };
  }, []);

  useEffect(() => {
    endRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [thread.length, busy]);

  const ask = async (q: string) => {
    const trimmed = q.trim();
    if (!trimmed || busy) return;
    const gen = ++genRef.current;
    setErr("");
    setBusy(true);
    setInput("");
    try {
      const next = await api.meetingsAsk(trimmed);
      if (gen === genRef.current) setThread(next);
    } catch (e) {
      if (gen === genRef.current) {
        setErr(String(e));
        setInput(trimmed);
      }
    } finally {
      if (gen === genRef.current) setBusy(false);
    }
  };

  const copyTurn = (idx: number, text: string) => {
    android.copyText(text);
    setCopiedIdx(idx);
    window.clearTimeout(copyTimer.current);
    copyTimer.current = window.setTimeout(() => setCopiedIdx(null), 1500);
  };

  return (
    <div style={{ display: "flex", flexDirection: "column", flex: 1, minHeight: 0 }}>
      <div className="scroll-pane">
        <div style={{ maxWidth: 680, margin: "0 auto", display: "flex", flexDirection: "column", gap: 10 }}>
          {thread.length === 0 ? (
            <div className="card" style={{ padding: 18 }}>
              <div className="kicker">Ask across all calls ({callCount})</div>
              <div style={{ fontWeight: 600, fontSize: 16, margin: "6px 0" }}>
                Search your memory privately on-device
              </div>
              <div className="faint" style={{ marginBottom: 12 }}>
                Every answer cites the exact phone calls it came from — tap any citation to jump straight to that call.
              </div>
              <div className="chips">
                {[
                  "What open follow-ups do I have?",
                  "What prices or deadlines were mentioned recently?",
                  "Summarize my calls from this week",
                ].map((q) => (
                  <button key={q} type="button" className="chip" disabled={!llmReady || busy || callCount === 0} onClick={() => ask(q)}>
                    {q}
                  </button>
                ))}
              </div>
            </div>
          ) : (
            thread.map((t, i) => (
              <div key={i} className={`bubble ${t.role}`}>
                {t.role === "ai" && t.sources && t.sources.length > 0 ? (
                  <AnswerWithCitations text={t.text} sources={t.sources} knownIds={knownIds} onOpenCall={onOpenCall} />
                ) : (
                  <div dir="auto">{t.text}</div>
                )}
                {t.role === "ai" && (
                  <div className="bubble-foot">
                    <span />
                    <button
                      type="button"
                      className="btn ghost small bubble-copy"
                      style={{ padding: "2px 8px", fontSize: 11.5 }}
                      onClick={() => copyTurn(i, t.text)}
                    >
                      {copiedIdx === i ? "Copied" : "Copy"}
                    </button>
                  </div>
                )}
              </div>
            ))
          )}
          {busy && <div className="bubble ai">Searching calls and writing answer…</div>}
          {err && <div className="err-box">{err}</div>}
          <div ref={endRef} />
        </div>
      </div>

      <div className="ask-dock">
        <form
          className="ask-form"
          style={{ maxWidth: 680, margin: "0 auto" }}
          onSubmit={(e) => {
            e.preventDefault();
            ask(input);
          }}
        >
          <input
            className="field"
            dir="auto"
            aria-label="Ask across all calls"
            placeholder={
              callCount === 0
                ? "Record or import a call first"
                : llmReady
                  ? "Ask anything across your calls…"
                  : "Notes AI is loading…"
            }
            disabled={!llmReady || busy || callCount === 0}
            value={input}
            onChange={(e) => setInput(e.target.value)}
          />
          {thread.length > 0 && (
            <button
              type="button"
              className="btn ghost small"
              disabled={busy}
              onClick={() => {
                genRef.current++;
                api.meetingsAskClear().catch(() => {});
                setThread([]);
              }}
            >
              Clear
            </button>
          )}
          <button className="btn primary small" type="submit" disabled={!llmReady || busy || !input.trim() || callCount === 0}>
            Ask
          </button>
        </form>
      </div>
    </div>
  );
}
