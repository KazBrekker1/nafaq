import { getPeerAudioPlayoutUs } from "./audioPlayback";
import {
  getOrCreatePeerState,
  peerMediaStates,
  peerStateIfInCall,
  requestKeyframe,
  rxStats,
  type PendingVideoFrame,
} from "./shared";

// Remote video: raw H.264 decoded in the WebView (WebCodecs) where supported,
// otherwise JPEG frames decoded by the backend, drawn to each peer's canvas.

// Constrained Baseline, level 3.1: covers openh264's output and the Android
// WebView encoder (which declares 3.1).
const DECODER_CODEC = "avc1.42E01F";
// A VideoDecoder global doesn't guarantee H.264 support (e.g. Linux WebKitGTK
// without the codec plugins); probe once and reuse the answer.
let webCodecsDecodeSupport: Promise<boolean> | null = null;
// Once real decoding proved unusable this stays set for the rest of the app
// session: every new call goes straight to JPEG instead of sitting through
// another 10–20 s of black video while the error storms repeat.
let webCodecsDisabled = false;
/** Drop deltas once this many chunks are waiting in a decoder. */
const MAX_DECODE_QUEUE = 3;
// A/V sync: a decoded frame this far ahead of the peer's audio playout waits
// (bounded); outside the window it's drawn immediately.
const SYNC_MIN_AHEAD_US = 35_000;
const SYNC_MAX_AHEAD_US = 400_000;
const MAX_SCHEDULED_FRAMES = 6;
export function supportsWebCodecsDecode(): Promise<boolean> {
  if (webCodecsDisabled) return Promise.resolve(false);
  if (!webCodecsDecodeSupport) {
    webCodecsDecodeSupport = typeof VideoDecoder === "undefined"
      ? Promise.resolve(false)
      : VideoDecoder.isConfigSupported({ codec: DECODER_CODEC })
        .then((support) => support.supported === true, () => false);
  }
  return webCodecsDecodeSupport;
}

const peerVideoDecoders = new Map<string, VideoDecoder>();
// Peers whose decoder hasn't yet seen its first keyframe. Feeding a fresh H.264
// decoder a delta frame before an IDR produces a decode error and a black
// canvas, so we drop deltas until the keyframe (requested when the peer's
// canvas mounts) arrives.
const peersAwaitingKeyframe = new Set<string>();

// Per-peer decode error tracking so a persistently broken stream (e.g. a
// corrupt or unsupported bitstream) doesn't spin the CPU recreating and
// immediately re-erroring the decoder on every incoming frame.
const peerDecoderErrorTimestamps = new Map<string, number[]>();
const peerDecoderCooldownUntil = new Map<string, number>();
const DECODER_ERROR_STORM_LIMIT = 3;
const DECODER_ERROR_STORM_WINDOW_MS = 10_000;
const DECODER_ERROR_COOLDOWN_MS = 10_000;
// isConfigSupported can say yes while real decoding keeps failing (WebKitGTK
// without codec plugins, flaky MediaCodec). After this many error storms —
// or an outright NotSupportedError — stop using WebCodecs for the session
// and have the backend send decoded JPEG frames instead.
const MAX_ERROR_STORMS_BEFORE_FALLBACK = 2;
let errorStorms = 0;
let onWebCodecsUnusable: (() => void) | null = null;

export function setWebCodecsFallbackHandler(handler: (() => void) | null) {
  onWebCodecsUnusable = handler;
}

function disableWebCodecs(reason: string) {
  if (webCodecsDisabled) return;
  webCodecsDisabled = true;
  console.warn(`[transport] WebCodecs decoding unusable (${reason}); falling back to JPEG frames`);
  destroyAllVideoDecoders();
  onWebCodecsUnusable?.();
}

function isVideoDecoderInCooldown(peerId: string): boolean {
  const until = peerDecoderCooldownUntil.get(peerId);
  if (until === undefined) return false;
  if (Date.now() >= until) {
    peerDecoderCooldownUntil.delete(peerId);
    return false;
  }
  return true;
}

// Called whenever a peer's decoder can no longer be trusted (WebCodecs
// `error` callback, or a synchronous throw from decode()/getOrCreateVideoDecoder
// finding an already-closed decoder). Tears the decoder down, re-arms the
// awaiting-first-keyframe gate so the replacement never gets fed a delta
// before an IDR, and asks the peer for a fresh keyframe. If errors keep
// recurring in a short window, backs off from recreating the decoder for a
// cooldown period instead of spinning.
function recoverVideoDecoder(peerId: string, reason: string, notSupported = false) {
  if (notSupported) {
    disableWebCodecs(reason);
    return;
  }
  destroyVideoDecoder(peerId);
  peersAwaitingKeyframe.add(peerId);

  const now = Date.now();
  const recent = (peerDecoderErrorTimestamps.get(peerId) ?? []).filter(
    (t) => now - t < DECODER_ERROR_STORM_WINDOW_MS,
  );
  recent.push(now);
  peerDecoderErrorTimestamps.set(peerId, recent);

  if (recent.length > DECODER_ERROR_STORM_LIMIT) {
    errorStorms += 1;
    if (errorStorms >= MAX_ERROR_STORMS_BEFORE_FALLBACK) {
      disableWebCodecs(reason);
      return;
    }
    peerDecoderErrorTimestamps.delete(peerId);
    peerDecoderCooldownUntil.set(peerId, now + DECODER_ERROR_COOLDOWN_MS);
    console.warn(
      `VideoDecoder for ${peerId} errored ${recent.length} times in ${DECODER_ERROR_STORM_WINDOW_MS}ms (${reason}); pausing decoder recreation for ${DECODER_ERROR_COOLDOWN_MS}ms`,
    );
  } else {
    console.warn(`VideoDecoder recovery for ${peerId}: ${reason}`);
  }

  requestKeyframe(peerId).catch(() => {});
}

function getOrCreateVideoDecoder(peerId: string, canvas: HTMLCanvasElement): VideoDecoder {
  let decoder = peerVideoDecoders.get(peerId);
  if (decoder && decoder.state === "closed") {
    // Per the WebCodecs spec, once `error` fires the decoder is permanently
    // closed — returning it here would silently drop every future frame.
    peerVideoDecoders.delete(peerId);
    decoder = undefined;
  }
  if (decoder) return decoder;

  peersAwaitingKeyframe.add(peerId);
  const ctx = canvas.getContext("2d")!;
  decoder = new VideoDecoder({
    output(frame: VideoFrame) {
      presentFrame(peerId, canvas, ctx, frame);
    },
    error(e: DOMException) {
      recoverVideoDecoder(peerId, `VideoDecoder error: ${e.message}`, e.name === "NotSupportedError");
    },
  });
  decoder.configure({
    codec: DECODER_CODEC,
    optimizeForLatency: true,
  });
  peerVideoDecoders.set(peerId, decoder);
  return decoder;
}

// ── Presentation (A/V sync) ─────────────────────────────────────────

interface ScheduledFrame {
  frame: VideoFrame;
  dueAt: number;
}

interface PeerFrameQueue {
  canvas: HTMLCanvasElement;
  ctx: CanvasRenderingContext2D;
  frames: ScheduledFrame[];
  timer: ReturnType<typeof setTimeout> | null;
}

const scheduledFrames = new Map<string, PeerFrameQueue>();

function drawFrame(canvas: HTMLCanvasElement, ctx: CanvasRenderingContext2D, frame: VideoFrame) {
  try {
    // Assigning width/height reallocates the canvas even when unchanged.
    if (canvas.width !== frame.displayWidth) canvas.width = frame.displayWidth;
    if (canvas.height !== frame.displayHeight) canvas.height = frame.displayHeight;
    ctx.drawImage(frame, 0, 0, canvas.width, canvas.height);
    rxStats.videoDrawn++;
  } finally {
    frame.close();
  }
}

/** How long (ms) to hold a frame so it lines up with the peer's audio. */
function syncDelayMs(peerId: string, tsUs: number): number {
  const playoutUs = getPeerAudioPlayoutUs(peerId);
  if (playoutUs === null) return 0;
  const aheadUs = tsUs - playoutUs;
  return aheadUs > SYNC_MIN_AHEAD_US && aheadUs < SYNC_MAX_AHEAD_US ? aheadUs / 1000 : 0;
}

function clearScheduledFrames(peerId: string) {
  const queue = scheduledFrames.get(peerId);
  if (!queue) return;
  if (queue.timer !== null) clearTimeout(queue.timer);
  for (const { frame } of queue.frames) frame.close();
  scheduledFrames.delete(peerId);
}

function armFrameTimer(peerId: string, queue: PeerFrameQueue) {
  if (queue.timer !== null) clearTimeout(queue.timer);
  queue.timer = null;
  const head = queue.frames[0];
  if (!head) {
    scheduledFrames.delete(peerId);
    return;
  }
  queue.timer = setTimeout(() => {
    queue.timer = null;
    flushDueFrames(peerId, queue);
  }, Math.max(0, head.dueAt - performance.now()));
}

// Draws the newest frame that is due; older due frames are superseded and
// closed immediately (never leak GPU memory), later ones keep waiting.
function flushDueFrames(peerId: string, queue: PeerFrameQueue) {
  if (scheduledFrames.get(peerId) !== queue) return;
  const now = performance.now() + 2;
  let due = -1;
  for (let i = 0; i < queue.frames.length; i++) {
    if (queue.frames[i]!.dueAt <= now) due = i;
    else break;
  }
  if (due >= 0) {
    const ready = queue.frames.splice(0, due + 1);
    const latest = ready.pop()!;
    for (const { frame } of ready) frame.close();
    drawFrame(queue.canvas, queue.ctx, latest.frame);
  }
  armFrameTimer(peerId, queue);
}

function presentFrame(peerId: string, canvas: HTMLCanvasElement, ctx: CanvasRenderingContext2D, frame: VideoFrame) {
  const delayMs = syncDelayMs(peerId, frame.timestamp);
  if (delayMs <= 0) {
    // Anything still waiting is older than this frame: drop it.
    clearScheduledFrames(peerId);
    drawFrame(canvas, ctx, frame);
    return;
  }
  let queue = scheduledFrames.get(peerId);
  if (queue && queue.canvas !== canvas) {
    clearScheduledFrames(peerId);
    queue = undefined;
  }
  if (!queue) {
    queue = { canvas, ctx, frames: [], timer: null };
    scheduledFrames.set(peerId, queue);
  }
  queue.frames.push({ frame, dueAt: performance.now() + delayMs });
  while (queue.frames.length > MAX_SCHEDULED_FRAMES) queue.frames.shift()!.frame.close();
  if (queue.frames.length === 1 || queue.timer === null) armFrameTimer(peerId, queue);
}

function destroyVideoDecoder(peerId: string) {
  clearScheduledFrames(peerId);
  const decoder = peerVideoDecoders.get(peerId);
  if (decoder && decoder.state !== "closed") {
    decoder.close();
  }
  peerVideoDecoders.delete(peerId);
  peersAwaitingKeyframe.delete(peerId);
}

export function forgetPeerVideoDecoderState(peerId: string) {
  destroyVideoDecoder(peerId);
  peerDecoderErrorTimestamps.delete(peerId);
  peerDecoderCooldownUntil.delete(peerId);
}

/** The chain for this peer is broken (e.g. its tile was paused): wait for,
 *  and ask for, a fresh keyframe before decoding again. */
export function resyncPeerVideo(peerId: string) {
  if (peerVideoDecoders.has(peerId)) peersAwaitingKeyframe.add(peerId);
  requestKeyframe(peerId, true).catch(() => {});
}

/** Per-call reset. Deliberately keeps webCodecsDisabled (app-session wide). */
export function resetWebCodecsFallback() {
  errorStorms = 0;
}

export function webCodecsDecodeDisabled() {
  return webCodecsDisabled;
}

export function destroyAllVideoDecoders() {
  for (const peerId of [...peerVideoDecoders.keys()]) {
    destroyVideoDecoder(peerId);
  }
  for (const peerId of [...scheduledFrames.keys()]) clearScheduledFrames(peerId);
  peerDecoderErrorTimestamps.clear();
  peerDecoderCooldownUntil.clear();
}

/** `tsUs` is the sender's timestamp in microseconds (EncodedVideoChunk's unit). */
export function handleRawNalu(peerId: string, tsUs: number, isKeyframe: boolean, h264Data: Uint8Array) {
  // A raw frame can still arrive between the JPEG fallback and Rust
  // applying the mode switch.
  if (webCodecsDisabled) return;
  const peerState = peerMediaStates.get(peerId);
  if (!peerState || peerState.videoPaused) return;
  if (!peerState.canvas) return;
  if (isVideoDecoderInCooldown(peerId)) {
    // Backing off from a recent error storm — keep asking for a
    // keyframe (debounced) but don't recreate the decoder every frame.
    requestKeyframe(peerId).catch(() => {});
    return;
  }
  const decoder = getOrCreateVideoDecoder(peerId, peerState.canvas);
  if (decoder.state === "closed") {
    recoverVideoDecoder(peerId, "decoder was already closed before decode");
    return;
  }
  if (isKeyframe) {
    peersAwaitingKeyframe.delete(peerId);
  } else if (peersAwaitingKeyframe.has(peerId)) {
    // Still waiting for an IDR — dropping this delta avoids a decoder error.
    // Keep asking (debounced): the keyframe requested when the canvas
    // mounted may have arrived before this bridge was registered.
    requestKeyframe(peerId).catch(() => {});
    return;
  } else if (decoder.decodeQueueSize >= MAX_DECODE_QUEUE) {
    // The decoder can't keep up: shed this delta rather than queueing
    // latency. The chain is broken now, so resume from the next keyframe.
    peersAwaitingKeyframe.add(peerId);
    requestKeyframe(peerId).catch(() => {});
    return;
  }
  try {
    decoder.decode(new EncodedVideoChunk({
      type: isKeyframe ? "key" : "delta",
      timestamp: tsUs,
      data: h264Data,
    }));
  } catch (e) {
    recoverVideoDecoder(peerId, `decode() threw: ${e instanceof Error ? e.message : String(e)}`);
  }
}

async function drawJpegToCanvas(
  canvas: HTMLCanvasElement,
  jpegBytes: Uint8Array,
  width: number,
  height: number,
) {
  const draw = (source: CanvasImageSource) => {
    if (canvas.width !== width) canvas.width = width;
    if (canvas.height !== height) canvas.height = height;
    const ctx = canvas.getContext("2d");
    if (ctx) {
      ctx.drawImage(source, 0, 0, width, height);
      rxStats.videoDrawn++;
    }
  };

  const blob = new Blob([jpegBytes as BlobPart], { type: "image/jpeg" });
  if (typeof createImageBitmap === "function") {
    const image = await createImageBitmap(blob);
    draw(image);
    image.close();
    return;
  }

  await new Promise<void>((resolve, reject) => {
    const url = URL.createObjectURL(blob);
    const image = new Image();
    image.onload = () => {
      draw(image);
      URL.revokeObjectURL(url);
      resolve();
    };
    image.onerror = () => {
      URL.revokeObjectURL(url);
      reject(new Error("JPEG image failed to load"));
    };
    image.src = url;
  });
}

export async function handleIncomingVideoFrame(
  peerId: string,
  timestamp: number,
  width: number,
  height: number,
  jpegBytes: Uint8Array,
) {
  const peerState = peerStateIfInCall(peerId);
  if (!peerState) return;
  const frame: PendingVideoFrame = { jpegBytes, width, height, timestamp };
  // Image decoding is async, so frames could finish out of order. Keep one
  // render in flight per peer; anything arriving meanwhile replaces the
  // waiting frame (latest wins) and is drawn when the current one is done.
  if (!peerState.canvas || peerState.jpegRendering) {
    peerState.pendingVideoFrame = frame;
    return;
  }

  peerState.jpegRendering = true;
  let next: PendingVideoFrame | null = frame;
  try {
    while (next && peerState.canvas) {
      const current: PendingVideoFrame = next;
      peerState.pendingVideoFrame = null;
      if (current.timestamp >= peerState.lastDrawnTimestamp) {
        await drawJpegToCanvas(peerState.canvas, current.jpegBytes, current.width, current.height);
        peerState.lastDrawnTimestamp = current.timestamp;
      }
      next = peerState.pendingVideoFrame;
    }
  } catch (error) {
    console.warn("[transport] Video frame render failed:", error);
  } finally {
    peerState.jpegRendering = false;
  }
}

export function registerPeerCanvas(peerId: string, canvas: HTMLCanvasElement | null) {
  // Function refs fire on every re-render of the tile, not just on mount —
  // only a real change may cost a decoder reset and a keyframe request.
  // A tile unmounting after its peer left must not recreate that peer's
  // state; a mounted tile always belongs to a peer in the call.
  const peerState = canvas ? getOrCreatePeerState(peerId) : peerMediaStates.get(peerId);
  if (!peerState || peerState.canvas === canvas) return;
  peerState.canvas = canvas;
  // The decoder's output callback draws to the canvas it was created with.
  destroyVideoDecoder(peerId);
  if (!canvas) {
    peerState.pendingVideoFrame = null;
    return;
  }
  if (peerState.pendingVideoFrame) {
    const frame = peerState.pendingVideoFrame;
    peerState.pendingVideoFrame = null;
    handleIncomingVideoFrame(peerId, frame.timestamp, frame.width, frame.height, frame.jpegBytes)
      .catch(() => {});
  } else {
    // A new call connection already starts with a keyframe (the sender's
    // writer and our reorder buffer both wait for one), but a canvas that
    // mounts later, or is replaced, needs a fresh one. Bypass the debounce:
    // a request moments ago (e.g. decoder recovery) would otherwise
    // suppress this one and leave the canvas black until the next IDR.
    peersAwaitingKeyframe.add(peerId);
    requestKeyframe(peerId, true).catch(() => {});
  }
}
