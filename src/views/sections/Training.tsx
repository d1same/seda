import { useCallback, useState } from "react";
import { api, type Settings, type TrainingStats } from "../../lib/api";
import { useOnHistory } from "../../lib/hooks";
import type { SectionId } from "../Main";
import { Head, ToggleRow, type Update } from "./ui";

export default function Training({ settings, update, go, embedded }: { settings: Settings; update: Update; go: (s: SectionId) => void; embedded?: boolean }) {
  const [stats, setStats] = useState<TrainingStats | null>(null);
  const load = useCallback(() => { api.trainingStats().then(setStats); }, []);
  useOnHistory(load);
  const minutes = (stats?.seconds ?? 0) / 60;

  return (
    <>
      {embedded ? (
        <p className="muted" style={{ margin: "8px 0 0", fontSize: 13 }}>
          Seda adapts to your accent and vocabulary as you go. Every correction in History or meeting notes updates your local recognition hints immediately.
        </p>
      ) : (
        <Head n="Self-learning" title="Adapt to your voice & vocabulary">
          Every correction you save teaches Seda your accent, names, and phrasing right away — completely locally on this PC.
        </Head>
      )}

      <div className="gauge">
        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "baseline", marginBottom: 6 }}>
          <div className="label">Saved voice corrections</div>
          <div className="mono" style={{ fontSize: 20 }}>
            {stats?.samples ?? 0} <span className="faint" style={{ fontSize: 13 }}>clips · {minutes.toFixed(1)} min · {stats?.total_dictations ?? 0} dictations</span>
          </div>
        </div>
        <p className="faint" style={{ margin: 0, fontSize: 12 }}>
          Learned terms and fixes feed directly into speech recognition and writing cleanup on your next dictation or meeting.
        </p>
      </div>

      <ol className="steps">
        <li><span><b>Dictate as usual.</b> Seda adapts to quiet microphones and diverse accents automatically.</span></li>
        <li><span><b>Correct any misheard word in History.</b> Seda learns accent and jargon fixes safely without corrupting normal phrasing. <button className="btn ghost small" onClick={() => go("history")}>Open History →</button></span></li>
        <li><span><b>Manage learned words & fixes anytime.</b> Review, add, or remove terms in Words. <button className="btn ghost small" onClick={() => go("words")}>Open Words →</button></span></li>
      </ol>

      <div className="group-label label">Recording storage</div>
      <ToggleRow
        title="Keep audio of my dictations"
        help="Optional local WAV backup of dictations stored only in your Seda data folder; deleting a history entry deletes its audio."
        on={settings.save_audio}
        onChange={(v) => update("save_audio", v)}
      />
    </>
  );
}
