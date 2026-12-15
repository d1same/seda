import { Component, StrictMode, type ErrorInfo, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import "./styles.css";
import { installCleanCopy } from "./lib/cleanCopy";
import App from "./App";

class ErrorBoundary extends Component<{ children: ReactNode }, { err: string | null }> {
  state: { err: string | null } = { err: null };
  static getDerivedStateFromError(error: unknown) {
    return { err: error instanceof Error ? error.message : String(error) };
  }
  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("Seda UI error:", error, info.componentStack);
  }
  render() {
    if (!this.state.err) return this.props.children;
    return (
      <div className="app-shell" style={{ justifyContent: "center", alignItems: "center", padding: 24 }}>
        <div className="card" style={{ maxWidth: 420, width: "100%" }}>
          <div style={{ fontWeight: 600, fontSize: 16, marginBottom: 6 }}>Something went wrong</div>
          <div className="err-box" style={{ marginBottom: 12 }}>{this.state.err}</div>
          <button type="button" className="btn primary small" onClick={() => location.reload()}>
            Reload Seda
          </button>
        </div>
      </div>
    );
  }
}

installCleanCopy();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <ErrorBoundary>
      <App />
    </ErrorBoundary>
  </StrictMode>
);
