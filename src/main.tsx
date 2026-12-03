import React from "react";
import ReactDOM from "react-dom/client";
import "@fontsource/ibm-plex-sans/400.css";
import "@fontsource/ibm-plex-sans/500.css";
import "@fontsource/ibm-plex-sans/600.css";
import "@fontsource/ibm-plex-mono/400.css";
import "@fontsource/ibm-plex-mono/500.css";
import "@fontsource/vazirmatn/400.css";
import "@fontsource/vazirmatn/500.css";
import "@fontsource/vazirmatn/600.css";
import "./styles.css";
import { installCleanCopy } from "./lib/cleanCopy";
import Main from "./views/Main";
import Pill from "./views/Pill";
import Fix from "./views/Fix";
import Call from "./views/Call";

installCleanCopy();

const view = new URLSearchParams(location.search).get("view");
document.documentElement.classList.add(`view-${view ?? "main"}`);
// Before the first paint: a dark color-scheme makes the icon's clear corners white.
if (view === "pill") document.documentElement.style.setProperty("color-scheme", "only light", "important");
const Root = view === "pill" ? Pill : view === "fix" ? Fix : view === "call" ? Call : Main;

// No browser context menu or reload shortcuts in a desktop app.
window.addEventListener("contextmenu", (e) => {
  if (!(e.target as HTMLElement).closest("input, textarea")) e.preventDefault();
});

class ErrorBoundary extends React.Component<{ children: React.ReactNode }, { err: string | null }> {
  state: { err: string | null } = { err: null };
  static getDerivedStateFromError(e: unknown) {
    return { err: e instanceof Error ? e.message : String(e) };
  }
  render() {
    if (!this.state.err) return this.props.children;
    return (
      <div style={{ padding: 32, color: "var(--fg, #eceae4)", background: "var(--bg, #141210)", height: "100vh", display: "flex", flexDirection: "column", gap: 12, justifyContent: "center", alignItems: "flex-start" }}>
        <div style={{ fontSize: 18, fontWeight: 600 }}>Something went wrong</div>
        <div style={{ opacity: 0.75, fontSize: 13, maxWidth: 520 }}>{this.state.err}</div>
        <button className="btn accent" onClick={() => location.reload()}>Reload Seda</button>
      </div>
    );
  }
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <ErrorBoundary>
      <Root />
    </ErrorBoundary>
  </React.StrictMode>,
);
