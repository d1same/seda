import { useEffect, useState } from "react";
import { api } from "../lib/api";
import { emitLocal, inTauri, on } from "../lib/events";
import Logo from "./Logo";
import "./call.css";

type Card = { state: "detected" | "starting" | "recording" | "ended" | "hidden"; app: string };

/** How long each card stays before it goes away by itself (a detected call counts as "Not now"). */
const LINGER: Record<string, number> = { detected: 45_000, recording: 5_000, ended: 8_000 };

/** The card in the bottom-right corner when a call starts or ends. */
export default function Call() {
  const [card, setCard] = useState<Card>({ state: "hidden", app: "" });
  const [err, setErr] = useState("");
  const [hovered, setHovered] = useState(false);

  useEffect(() => {
    const un = on<Card>("call", (next) => {
      setErr("");
      setCard(next);
    });
    if (inTauri) {
      api.getCallState().then((cur) => {
        if (cur && cur.state && cur.state !== "hidden") {
          setErr("");
          setCard(cur);
        }
      }).catch(() => {});
    } else {
      setTimeout(() => emitLocal("call", { state: "detected", app: "Microsoft Teams call" }), 300);
    }
    return un;
  }, []);
  useEffect(() => {
    if (hovered) return;
    const ms = LINGER[card.state];
    if (!ms) return;
    const t = setTimeout(() => (card.state === "detected" ? api.callDismiss() : api.callHide()), ms);
    return () => clearTimeout(t);
  }, [card, hovered]);

  if (card.state === "hidden") return <div className="call-card" />;
  // "Microsoft Teams call" reads as "Teams call" on a card this small.
  const phrase = card.app.replace(/^Microsoft\s+/i, "").trim();
  const shortApp = phrase.replace(/\s+(call|meeting|huddle)$/i, "").trim();
  const via = shortApp && shortApp.toLowerCase() !== "call" ? ` · ${shortApp}` : "";
  const text = {
    detected: [phrase ? `${phrase} started` : "Call started", "Take notes with Seda?"],
    starting: [`Starting notes${via}`, "Opening the microphone…"],
    recording: [`Taking notes${via}`, "Stops by itself when the call ends"],
    ended: ["Call ended", "Writing your notes…"],
  }[card.state];

  const startNotes = () => {
    const app = card.app;
    // The mic takes a second or two. Change the card on this click so it doesn't feel missed.
    setErr("");
    setCard({ state: "starting", app });
    api.callStart().then(
      () => setCard((c) => (c.state === "starting" ? { state: "recording", app } : c)),
      (e) => {
        setErr(e instanceof Error ? e.message : String(e));
        setCard((c) => (c.state === "starting" ? { state: "detected", app } : c));
      },
    );
  };

  return (
    <div className={`call-card ${card.state}`} onMouseEnter={() => setHovered(true)} onMouseLeave={() => setHovered(false)}>
      <Logo size={32} pulse={card.state === "recording" || card.state === "starting"} outline={false} />
      <div className="call-text">
        <b>{text[0]}</b>
        <span>{card.state === "detected" && err ? err : text[1]}</span>
      </div>
      <div className="call-acts">
        {card.state === "detected" ? (
          <>
            <button className="primary" onClick={startNotes}>Take notes</button>
            <button onClick={() => api.callDismiss()}>Not now</button>
          </>
        ) : card.state === "starting" ? (
          <>
            <button className="primary" disabled aria-busy="true">Starting…</button>
            <button disabled aria-label="Close">✕</button>
          </>
        ) : (
          <>
            <button className="primary" onClick={() => api.callOpen()}>{card.state === "ended" ? "Open notes" : "Open"}</button>
            <button onClick={() => api.callHide()} aria-label="Close">✕</button>
          </>
        )}
      </div>
    </div>
  );
}
