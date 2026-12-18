// Shared video decode & A/V frame-scheduling constants/helpers used by both
// receiveVideo.ts (main thread) and videoWorker.ts (dedicated worker).
// Keep DOM-free and Tauri-free so it runs identically inside Web Workers.

// Constrained Baseline, level 3.1: covers openh264's output and the Android
// WebView encoder (which declares 3.1).
export const DECODER_CODEC = "avc1.42E01F";
/** Drop deltas once this many chunks are waiting in a decoder. */
export const MAX_DECODE_QUEUE = 3;
// A/V sync: a decoded frame this far ahead of the peer's audio playout waits
// (bounded); outside the window it's drawn immediately.
export const SYNC_MIN_AHEAD_US = 35_000;
export const SYNC_MAX_AHEAD_US = 400_000;
export const MAX_SCHEDULED_FRAMES = 6;
export const DUE_FRAME_TOLERANCE_MS = 2;

export interface ScheduledFrame {
  frame: VideoFrame;
  dueAt: number;
}

/** Shared wall-clock time (ms) aligned across main thread and Web Workers. */
export function wallMs(): number {
  return performance.timeOrigin + performance.now();
}

/** How long (ms) to hold a decoded frame so it lines up with audio playout. */
export function computeSyncDelayMs(tsUs: number, playoutUs: number | null): number {
  if (playoutUs === null) return 0;
  const aheadUs = tsUs - playoutUs;
  return aheadUs > SYNC_MIN_AHEAD_US && aheadUs < SYNC_MAX_AHEAD_US ? aheadUs / 1000 : 0;
}

export function pushScheduledFrame(frames: ScheduledFrame[], frame: VideoFrame, dueAt: number): void {
  frames.push({ frame, dueAt });
  while (frames.length > MAX_SCHEDULED_FRAMES) frames.shift()!.frame.close();
}

/**
 * Pops every frame due by `nowMs`, closes superseded older frames, and returns
 * the newest due frame (or null if none are due yet).
 */
export function takeLatestDueFrame(
  frames: ScheduledFrame[],
  nowMs = performance.now() + DUE_FRAME_TOLERANCE_MS,
): VideoFrame | null {
  let due = -1;
  for (let i = 0; i < frames.length; i++) {
    if (frames[i]!.dueAt <= nowMs) due = i;
    else break;
  }
  if (due < 0) return null;
  const ready = frames.splice(0, due + 1);
  const latest = ready.pop()!;
  for (const { frame } of ready) frame.close();
  return latest.frame;
}

export function closeScheduledFrames(frames: ScheduledFrame[]): void {
  for (const { frame } of frames) frame.close();
  frames.length = 0;
}
