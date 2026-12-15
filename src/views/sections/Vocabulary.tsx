import { useCallback, useEffect, useState } from "react";
import { api, type Fix } from "../../lib/api";
import { on } from "../../lib/events";
import { Head } from "./ui";

export default function Vocabulary() {
  const [terms, setTerms] = useState<string[]>([]);
  const [fixes, setFixes] = useState<Fix[]>([]);
  const [term, setTerm] = useState("");
  const [wrong, setWrong] = useState("");
  const [right, setRight] = useState("");
  const [err, setErr] = useState("");

  const load = useCallback(() => {
    api.vocabList().then(setTerms).catch(() => {});
    api.fixesList().then(setFixes).catch(() => {});
  }, []);
  useEffect(() => {
    load();
    return on("vocab-changed", load);
  }, [load]);

  const addTerm = async () => {
    const items = term.split(/[,،\n]/).map((s) => s.trim()).filter(Boolean);
    if (!items.length) return;
    setErr("");
    try {
      for (const t of items) await api.vocabAdd(t);
      setTerm("");
      load();
    } catch (e) { setErr(String(e)); }
  };
  const addFix = async () => {
    if (!wrong.trim() || !right.trim()) return;
    setErr("");
    try {
      await api.fixAdd(wrong, right);
      setWrong("");
      setRight("");
      load();
    } catch (e) { setErr(String(e)); }
  };

  return (
    <>
      <Head n="Words" title="Words">
        Names and terms Seda should always spell your way.
      </Head>
      {err && <div className="error-text" style={{ marginBottom: 10 }}>{err}</div>}

      <div className="add-row">
        <input className="field" dir="auto" aria-label="Add vocabulary words" placeholder="e.g. Alex Morgan, Jira, Kubernetes, staging" value={term}
          onChange={(e) => setTerm(e.target.value)} onKeyDown={(e) => e.key === "Enter" && addTerm()} />
        <button className="btn primary" disabled={!term.trim()} onClick={addTerm}>Add</button>
      </div>
      <div className="chips">
        {terms.map((t) => (
          <span key={t} className="chip">
            <span className="bidi-clip" dir="auto">{t}</span>
            <button aria-label={`Remove ${t}`} onClick={async () => { try { await api.vocabRemove(t); load(); } catch (e) { setErr(String(e)); } }}>×</button>
          </span>
        ))}
        {terms.length === 0 && (
          <div className="empty compact">
            <div className="big">No words yet</div>
            Start with the people you work with.
          </div>
        )}
      </div>

      <div className="group-label">Learned fixes</div>
      <p className="muted" style={{ margin: "10px 0 0", fontSize: 13 }}>
        Case-insensitive replacements that also guide speech recognition and writing cleanup. Seda learns these safely when you correct dictations in History or fix names in meeting notes.
      </p>
      <div className="add-row">
        <input className="field" dir="auto" aria-label="Misheard word or phrase" placeholder="When it writes…" value={wrong} onChange={(e) => setWrong(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && addFix()} />
        <input className="field" dir="auto" aria-label="Replacement word or phrase" placeholder="…write this instead" value={right} onChange={(e) => setRight(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && addFix()} />
        <button className="btn primary" disabled={!wrong.trim() || !right.trim()} onClick={addFix}>Add</button>
      </div>
      <table className="fix-table">
        <tbody>
          {fixes.map((f) => (
            <tr key={f.wrong}>
              <td><span className="bidi-clip w" dir="auto">{f.wrong}</span></td>
              <td className="arrow" aria-label="becomes">→</td>
              <td><span className="bidi-clip r" dir="auto">{f.right}</span></td>
              <td className="uses">used {f.hits}×</td>
              <td className="act">
                <button className="btn ghost small" onClick={async () => { try { await api.fixRemove(f.wrong); load(); } catch (e) { setErr(String(e)); } }}>Remove</button>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      {fixes.length === 0 && (
        <div className="empty compact">
          <div className="big">No fixes yet</div>
          Correct a dictation in History and Seda remembers it.
        </div>
      )}
    </>
  );
}
