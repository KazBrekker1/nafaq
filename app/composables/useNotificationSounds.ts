import { useSettings } from "./useSettings";

let audioCtx: AudioContext | null = null;
// An open AudioContext holds an OS audio session (on Android/iOS that can
// keep the media route claimed and the device awake), so the context is
// closed shortly after the last scheduled tone ends and recreated on demand.
let closeTimer: ReturnType<typeof setTimeout> | null = null;
let lastToneEnd = 0; // in ctx.currentTime seconds
const IDLE_CLOSE_MS = 1500;

function getCtx(): AudioContext | null {
  if (typeof AudioContext === "undefined") return null;
  if (!audioCtx) {
    try {
      audioCtx = new AudioContext({ sampleRate: 48000 });
    } catch {
      try {
        audioCtx = new AudioContext();
      } catch {
        return null;
      }
    }
    lastToneEnd = 0;
  }
  if (audioCtx.state !== "running") audioCtx.resume().catch(() => {});
  return audioCtx;
}

function closeCtx() {
  if (closeTimer) { clearTimeout(closeTimer); closeTimer = null; }
  const ctx = audioCtx;
  audioCtx = null;
  ctx?.close().catch(() => {});
}

function scheduleClose() {
  const ctx = audioCtx;
  if (!ctx) return;
  if (closeTimer) clearTimeout(closeTimer);
  const remainingMs = Math.max(0, (lastToneEnd - ctx.currentTime) * 1000);
  closeTimer = setTimeout(() => {
    closeTimer = null;
    // A tone scheduled meanwhile pushed lastToneEnd out: wait for it.
    if (audioCtx === ctx && ctx.currentTime < lastToneEnd) scheduleClose();
    else if (audioCtx === ctx) closeCtx();
  }, remainingMs + IDLE_CLOSE_MS);
}

function playTone(frequency: number, durationMs: number, volume: number, startOffset = 0) {
  const ctx = getCtx();
  if (!ctx) return;
  const osc = ctx.createOscillator();
  const gain = ctx.createGain();
  osc.type = "sine";
  osc.frequency.value = frequency;
  gain.gain.value = volume;
  const start = ctx.currentTime + startOffset;
  const end = start + durationMs / 1000;
  gain.gain.setValueAtTime(volume, start);
  gain.gain.exponentialRampToValueAtTime(0.001, end);
  osc.connect(gain);
  gain.connect(ctx.destination);
  osc.start(start);
  osc.stop(end + 0.05);
  lastToneEnd = Math.max(lastToneEnd, end + 0.05);
  scheduleClose();
}

export function useNotificationSounds() {
  const { settings } = useSettings();

  function enabled(): boolean {
    return settings.value.soundEffectsEnabled !== false;
  }

  function playPeerConnected() {
    if (!enabled()) return;
    playTone(523, 120, 0.15, 0);      // C5
    playTone(659, 120, 0.15, 0.12);   // E5
  }

  function playPeerLeft() {
    if (!enabled()) return;
    playTone(659, 120, 0.12, 0);      // E5
    playTone(440, 180, 0.12, 0.12);   // A4
  }

  function playMessageReceived() {
    if (!enabled()) return;
    playTone(784, 80, 0.08);          // G5 short blip
  }

  function playIncomingRing(): () => void {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    function ring() {
      if (stopped) return;
      if (enabled()) {
        playTone(523, 150, 0.15, 0);       // C5
        playTone(659, 150, 0.15, 0.18);    // E5
        playTone(784, 200, 0.15, 0.36);    // G5
      }
      timer = setTimeout(() => {
        timer = null;
        if (!stopped) ring();
      }, 2000);
    }
    ring();
    return () => {
      stopped = true;
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
    };
  }

  return { playPeerConnected, playPeerLeft, playMessageReceived, playIncomingRing };
}

// Browsers cap concurrent AudioContexts (~6 in Chromium); a reloaded module
// would otherwise strand the old context until GC and eventually starve the app.
if (import.meta.hot) {
  import.meta.hot.dispose(closeCtx);
}
