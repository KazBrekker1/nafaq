import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { isMobileDevice } from "~/utils/platform";

// State and helpers shared by the media transport modules (audio playback,
// video receive, receive bridge, capture). useMediaTransport orchestrates them.

export const isMobile = isMobileDevice();

const KEYFRAME_REQUEST_DEBOUNCE_MS = 300;
const AUDIO_CONTEXT_RESUME_TIMEOUT_MS = 1500;

// ── Run tokens ──────────────────────────────────────────────────────
// Setup is a chain of awaits that stop() can land in the middle of. Each run
// captures the token it started with and bails out after every await once it
// changed, so a stale setup can't resume and re-register bridges, listeners
// or intervals after teardown. Receive and capture have separate tokens:
// restartSending() tears down capture only and must not cancel receiving.
let receiveRunToken = 0; // bumped by stop()
let captureRunToken = 0; // bumped by teardownCapture() (and so by stop())

export function currentReceiveRun() {
  return receiveRunToken;
}

export function bumpReceiveRun() {
  receiveRunToken++;
}

export function currentCaptureRun() {
  return captureRunToken;
}

export function bumpCaptureRun() {
  captureRunToken++;
}

export class TransportStoppedError extends Error {
  constructor() {
    super("stopped");
  }
}

export function ensureReceiveRun(token: number) {
  if (token !== receiveRunToken) throw new TransportStoppedError();
}

export function ensureCaptureRun(token: number) {
  if (token !== captureRunToken) throw new TransportStoppedError();
}

// listen() for a receive run: a listener that resolves after stop() is
// unregistered on the spot instead of leaking into the next call.
export async function listenForRun<T>(token: number, event: string, handler: (event: { payload: T }) => void) {
  const unlisten = await listen<T>(event, handler);
  if (token !== receiveRunToken) {
    unlisten();
    throw new TransportStoppedError();
  }
  return unlisten;
}

// ── Per-peer receive state ──────────────────────────────────────────

export interface PendingVideoFrame {
  jpegBytes: Uint8Array;
  width: number;
  height: number;
  timestamp: number;
}

/** The video layer we subscribe to from a peer ("none" = paused). */
export type VideoLayerChoice = "high" | "low" | "none";

export interface PeerMediaState {
  canvas: HTMLCanvasElement | null;
  speaking: boolean;
  /** Smoothed level (0..255, the 0x16 rms scale). */
  lastAudioRms: number;
  speakingSince: number;
  lastSpeakingTime: number;
  /** When the peer was last in a mixed frame; silence decays speaking state. */
  lastAudioAt: number;
  lastKeyframeRequestAt: number;
  pendingVideoFrame: PendingVideoFrame | null;
  /** A JPEG frame is being decoded/drawn; newer ones wait in pendingVideoFrame. */
  jpegRendering: boolean;
  lastDrawnTimestamp: number;
  videoLayer: VideoLayerChoice;
  /** Peer timestamp minus mix timestamp of its latest mixed frame (A/V sync). */
  audioOffsetUs: number | null;
}

export const peerMediaStates = new Map<string, PeerMediaState>();
let peerIdsProvider: (() => string[]) | null = null;

export function setPeerIdsProvider(provider: (() => string[]) | null) {
  peerIdsProvider = provider;
}

/** Peers currently in the call, or null when no call is receiving. */
export function currentPeerCount(): number | null {
  return peerIdsProvider ? peerIdsProvider().length : null;
}

export function getOrCreatePeerState(peerId: string): PeerMediaState {
  let state = peerMediaStates.get(peerId);
  if (!state) {
    state = {
      canvas: null,
      speaking: false,
      lastAudioRms: 0,
      speakingSince: 0,
      lastSpeakingTime: 0,
      lastAudioAt: 0,
      lastKeyframeRequestAt: 0,
      pendingVideoFrame: null,
      jpegRendering: false,
      lastDrawnTimestamp: 0,
      videoLayer: "high",
      audioOffsetUs: null,
    };
    peerMediaStates.set(peerId, state);
  }
  return state;
}

// For paths driven by packets or timers rather than the peer's tile: a peer
// that already left (late audio packet, keyframe retry) must not be
// resurrected with fresh state.
export function peerStateIfInCall(peerId: string): PeerMediaState | null {
  const existing = peerMediaStates.get(peerId);
  if (existing) return existing;
  if (!peerIdsProvider?.().includes(peerId)) return null;
  return getOrCreatePeerState(peerId);
}

async function sendControl(peerId: string, action: Record<string, unknown>) {
  await invoke("send_control", { peerId, action });
}

export async function requestKeyframe(peerId: string, force = false) {
  const peerState = peerStateIfInCall(peerId);
  if (!peerState) return;
  const now = Date.now();
  if (!force && now - peerState.lastKeyframeRequestAt < KEYFRAME_REQUEST_DEBOUNCE_MS) return;
  peerState.lastKeyframeRequestAt = now;
  if (peerState.videoLayer === "none") return;
  sendControl(peerId, { action: "keyframe_request", layer: peerState.videoLayer }).catch(() => {});
}

// ── AudioContext helpers ────────────────────────────────────────────

// AudioContext.resume() can stay pending forever without a user gesture
// (WebKit, Android WebView) — never let it block call setup.
export async function resumeWithTimeout(ctx: AudioContext) {
  if (ctx.state === "running") return true;
  const resumed = await Promise.race([
    ctx.resume().then(() => true, () => false),
    new Promise<boolean>((resolve) => setTimeout(() => resolve(false), AUDIO_CONTEXT_RESUME_TIMEOUT_MS)),
  ]);
  // Re-read state: TS narrowed it above, but resume() changed it.
  return resumed && (ctx.state as AudioContextState) === "running";
}

// Keep a context running across interruptions (incoming phone call, sleep,
// Bluetooth route change): resume on statechange, and on the next user
// gesture when the platform refuses to resume without one. `dispose` removes
// any pending gesture listeners; it also runs by itself once the context
// closes, so a closed context never leaves document listeners behind.
export function keepContextRunning(ctx: AudioContext, label: string) {
  let gestureHandler: (() => void) | null = null;

  const removeGestureHandler = () => {
    if (!gestureHandler) return;
    document.removeEventListener("touchstart", gestureHandler);
    document.removeEventListener("click", gestureHandler);
    gestureHandler = null;
  };

  const resumeOnGesture = () => {
    if (ctx.state === "closed" || gestureHandler) return;
    const handler = () => {
      removeGestureHandler();
      if (ctx.state !== "closed" && ctx.state !== "running") ctx.resume().catch(() => {});
    };
    gestureHandler = handler;
    document.addEventListener("touchstart", handler, { once: true, passive: true });
    document.addEventListener("click", handler, { once: true });
  };

  const onStateChange = () => {
    if (ctx.state === "closed") {
      dispose();
      return;
    }
    // "interrupted" is WebKit's state for OS-level interruptions.
    if (ctx.state === "suspended" || (ctx.state as string) === "interrupted") {
      console.warn(`[transport] ${label} AudioContext ${ctx.state}; resuming`);
      resumeWithTimeout(ctx).then((ok) => { if (!ok) resumeOnGesture(); });
    }
  };

  function dispose() {
    removeGestureHandler();
    ctx.removeEventListener("statechange", onStateChange);
  }

  ctx.addEventListener("statechange", onStateChange);
  return { resumeOnGesture, dispose };
}

/** AudioContext at `sampleRate` where the platform allows it; otherwise the
 *  device default (worklets resample to/from 48 kHz). */
export function createAudioContext(sampleRate = 48_000): AudioContext {
  try {
    return new AudioContext({ sampleRate, latencyHint: "interactive" });
  } catch {
    return new AudioContext({ latencyHint: "interactive" });
  }
}

/** Mic RMS (0..1) → meter level (0..1) on a -60..0 dBFS scale, in 0.02 steps. */
export function micLevelFromRms(rms: number): number {
  if (!(rms > 0)) return 0;
  const db = 20 * Math.log10(rms);
  const level = Math.max(0, Math.min(1, (db + 60) / 60));
  return Math.round(level * 50) / 50;
}

// ── Receive diagnostics ─────────────────────────────────────────────
// Cheap counters logged as one `[stats]` line every few seconds during a
// call (forwarded to the backend log), so "no audio/video" reports show
// which stage the media stops at.
export const rxStats = { "audio-mixed": 0, h264: 0, jpeg: 0, audioPlayed: 0, videoDrawn: 0 };
export function resetRxStats() {
  rxStats["audio-mixed"] = rxStats.h264 = rxStats.jpeg = rxStats.audioPlayed = rxStats.videoDrawn = 0;
}
