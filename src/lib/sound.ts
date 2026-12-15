/**
 * Pleasant, clearly audible status chimes for dictation phases.
 * Properly awaits AudioContext.resume() before scheduling notes so Windows WASAPI
 * never clips or drops the start chime after idle suspend.
 */

export type SoundVolume = "low" | "medium" | "high";
export type CueKind = "start" | "stop" | "done" | "error";

const VOLUME_SCALE: Record<SoundVolume, number> = {
  low: 0.6,
  medium: 1.0,
  high: 1.5,
};

let audioCtx: AudioContext | null = null;
let suspendTimer: number | undefined;

function scheduleNotes(ctx: AudioContext, freqs: number[], baseGain: number, noteMs: number, stepMs: number) {
  // Small lead prevents WASAPI stream warm-up from clipping the very first milliseconds.
  const t0 = ctx.currentTime + 0.015;
  const dur = noteMs / 1000;
  const step = stepMs / 1000;

  freqs.forEach((f, i) => {
    const start = t0 + i * step;

    // Fundamental sine + gentle 2nd harmonic (20%) for warmth & clarity on laptop speakers.
    const main = ctx.createOscillator();
    const harm = ctx.createOscillator();
    const mainGain = ctx.createGain();
    const harmGain = ctx.createGain();

    main.type = "sine";
    main.frequency.value = f;
    harm.type = "sine";
    harm.frequency.value = f * 2;

    const peak = Math.min(0.32, baseGain);
    mainGain.gain.setValueAtTime(0.0001, start);
    mainGain.gain.linearRampToValueAtTime(peak, start + 0.01);
    mainGain.gain.exponentialRampToValueAtTime(0.0001, start + dur);

    harmGain.gain.setValueAtTime(0.0001, start);
    harmGain.gain.linearRampToValueAtTime(peak * 0.2, start + 0.01);
    harmGain.gain.exponentialRampToValueAtTime(0.0001, start + dur * 0.75);

    main.connect(mainGain).connect(ctx.destination);
    harm.connect(harmGain).connect(ctx.destination);

    main.start(start);
    harm.start(start);
    main.stop(start + dur + 0.02);
    harm.stop(start + dur + 0.02);
  });

  clearTimeout(suspendTimer);
  // Keep WASAPI alive for 4 s so start → stop → done chimes within one dictation never
  // suffer suspend/resume latency, then release the audio thread when Seda sits idle.
  suspendTimer = window.setTimeout(() => {
    audioCtx?.suspend().catch(() => {});
  }, 4000);
}

export async function playCue(kind: CueKind, volume: SoundVolume = "medium"): Promise<void> {
  try {
    // Cancel any pending idle suspend BEFORE awaiting resume() so a timer firing mid-resume
    // cannot suspend the AudioContext right before notes are scheduled.
    clearTimeout(suspendTimer);
    if (audioCtx && audioCtx.state === "closed") audioCtx = null;
    audioCtx ??= new AudioContext();
    if (audioCtx.state === "suspended") {
      await audioCtx.resume();
    }
    const scale = VOLUME_SCALE[volume] ?? 1.0;
    switch (kind) {
      case "start":
        // Crisp rising fifth (D5 → A5): unmistakable "recording started".
        scheduleNotes(audioCtx, [587.33, 880], 0.18 * scale, 145, 65);
        break;
      case "stop":
        // Crisp falling fourth (G5 → C5): unmistakable "stopped, transcribing now".
        scheduleNotes(audioCtx, [783.99, 523.25], 0.16 * scale, 140, 65);
        break;
      case "done":
        // Soft bright confirmation ping (C6): "pasted".
        scheduleNotes(audioCtx, [1046.5], 0.13 * scale, 130, 50);
        break;
      case "error":
        // Gentle low double-tap (F4 → D4): "cancelled / nothing heard / error".
        scheduleNotes(audioCtx, [349.23, 293.66], 0.14 * scale, 130, 75);
        break;
    }
  } catch {
    /* Audio cues are optional and must never block UI updates. */
  }
}
