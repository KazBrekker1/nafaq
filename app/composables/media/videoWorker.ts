// Remote video off the main thread: each peer's <canvas> is transferred here
// (OffscreenCanvas), raw H.264 is decoded with WebCodecs and drawn in step
// with the peer's audio, or backend-decoded JPEG frames are drawn. Driven by
// receiveVideo.ts, which keeps the error-storm / keyframe policy.

import type { VideoWorkerEvent, VideoWorkerRequest } from "./videoWorkerProtocol";

const DECODER_CODEC = "avc1.42E01F";
const MAX_DECODE_QUEUE = 3;
const SYNC_MIN_AHEAD_US = 35_000;
const SYNC_MAX_AHEAD_US = 400_000;
const MAX_SCHEDULED_FRAMES = 6;
/** Playout estimates older than this are not trusted for A/V sync. */
const SYNC_MAX_AGE_MS = 500;
const STATS_INTERVAL_MS = 1000;

interface ScheduledFrame {
  frame: VideoFrame;
  dueAt: number;
}

interface PendingJpeg {
  bytes: Uint8Array;
  width: number;
  height: number;
  tsUs: number;
}

interface Surface {
  canvas: OffscreenCanvas;
  ctx: OffscreenCanvasRenderingContext2D;
}

interface PeerVideo {
  canvasId: number;
  canvas: OffscreenCanvas;
  ctx: OffscreenCanvasRenderingContext2D;
  decoder: VideoDecoder | null;
  awaitingKeyframe: boolean;
  /** Sender-clock audio playout (µs) at wall time `syncAt` (ms), or null. */
  playoutUs: number | null;
  syncAt: number;
  frames: ScheduledFrame[];
  timer: ReturnType<typeof setTimeout> | null;
  jpegRendering: boolean;
  pendingJpeg: PendingJpeg | null;
  lastJpegTs: number;
}

const scope = self as unknown as {
  onmessage: ((event: MessageEvent<VideoWorkerRequest>) => void) | null;
  postMessage(message: VideoWorkerEvent): void;
};
const surfaces = new Map<number, Surface>();
const peers = new Map<string, PeerVideo>();
let drawn = 0;

/** Same clock as the main thread's `performance.timeOrigin + now()`. */
function wallMs() {
  return performance.timeOrigin + performance.now();
}

function post(message: VideoWorkerEvent) {
  scope.postMessage(message);
}

function draw(peer: PeerVideo, source: VideoFrame | ImageBitmap, width: number, height: number) {
  if (peer.canvas.width !== width) peer.canvas.width = width;
  if (peer.canvas.height !== height) peer.canvas.height = height;
  peer.ctx.drawImage(source, 0, 0, width, height);
  drawn++;
}

function drawFrame(peer: PeerVideo, frame: VideoFrame) {
  try {
    draw(peer, frame, frame.displayWidth, frame.displayHeight);
  } finally {
    frame.close();
  }
}

function clearScheduled(peer: PeerVideo) {
  if (peer.timer !== null) clearTimeout(peer.timer);
  peer.timer = null;
  for (const { frame } of peer.frames) frame.close();
  peer.frames = [];
}

function syncDelayMs(peer: PeerVideo, tsUs: number): number {
  if (peer.playoutUs === null) return 0;
  const age = wallMs() - peer.syncAt;
  if (age < 0 || age > SYNC_MAX_AGE_MS) return 0;
  const aheadUs = tsUs - (peer.playoutUs + age * 1000);
  return aheadUs > SYNC_MIN_AHEAD_US && aheadUs < SYNC_MAX_AHEAD_US ? aheadUs / 1000 : 0;
}

function armTimer(peer: PeerVideo) {
  if (peer.timer !== null) clearTimeout(peer.timer);
  peer.timer = null;
  const head = peer.frames[0];
  if (!head) return;
  peer.timer = setTimeout(() => {
    peer.timer = null;
    flushDue(peer);
  }, Math.max(0, head.dueAt - performance.now()));
}

// Draws the newest due frame; older due ones are superseded and closed.
function flushDue(peer: PeerVideo) {
  const now = performance.now() + 2;
  let due = -1;
  for (let i = 0; i < peer.frames.length; i++) {
    if (peer.frames[i]!.dueAt <= now) due = i;
    else break;
  }
  if (due >= 0) {
    const ready = peer.frames.splice(0, due + 1);
    const latest = ready.pop()!;
    for (const { frame } of ready) frame.close();
    drawFrame(peer, latest.frame);
  }
  armTimer(peer);
}

function present(peer: PeerVideo, frame: VideoFrame) {
  const delayMs = syncDelayMs(peer, frame.timestamp);
  if (delayMs <= 0) {
    clearScheduled(peer);
    drawFrame(peer, frame);
    return;
  }
  peer.frames.push({ frame, dueAt: performance.now() + delayMs });
  while (peer.frames.length > MAX_SCHEDULED_FRAMES) peer.frames.shift()!.frame.close();
  if (peer.timer === null) armTimer(peer);
}

function destroyDecoder(peer: PeerVideo) {
  clearScheduled(peer);
  if (peer.decoder && peer.decoder.state !== "closed") peer.decoder.close();
  peer.decoder = null;
  peer.awaitingKeyframe = true;
}

function decoderFor(peerId: string, peer: PeerVideo): VideoDecoder {
  if (peer.decoder && peer.decoder.state !== "closed") return peer.decoder;
  peer.awaitingKeyframe = true;
  const decoder = new VideoDecoder({
    output: (frame) => {
      if (peers.get(peerId) === peer && peer.decoder === decoder) present(peer, frame);
      else frame.close();
    },
    error: (e) => {
      if (peer.decoder !== decoder) return;
      destroyDecoder(peer);
      post({ type: "error", peerId, reason: `VideoDecoder error: ${e.message}`, notSupported: e.name === "NotSupportedError" });
    },
  });
  decoder.configure({ codec: DECODER_CODEC, optimizeForLatency: true });
  peer.decoder = decoder;
  return decoder;
}

function decode(peerId: string, peer: PeerVideo, tsUs: number, key: boolean, data: Uint8Array) {
  let decoder: VideoDecoder;
  try {
    decoder = decoderFor(peerId, peer);
  } catch (e) {
    destroyDecoder(peer);
    post({ type: "error", peerId, reason: `VideoDecoder setup failed: ${String(e)}`, notSupported: false });
    return;
  }
  if (key) {
    peer.awaitingKeyframe = false;
  } else if (peer.awaitingKeyframe || decoder.decodeQueueSize >= MAX_DECODE_QUEUE) {
    // No IDR yet, or the decoder can't keep up: shed the delta and resume
    // from the next keyframe.
    peer.awaitingKeyframe = true;
    post({ type: "need-keyframe", peerId });
    return;
  }
  try {
    decoder.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp: tsUs, data }));
  } catch (e) {
    destroyDecoder(peer);
    post({ type: "error", peerId, reason: `decode() threw: ${e instanceof Error ? e.message : String(e)}`, notSupported: false });
  }
}

// Latest wins: one JPEG decode in flight per peer.
async function drawJpeg(peerId: string, peer: PeerVideo, jpeg: PendingJpeg) {
  if (peer.jpegRendering) {
    peer.pendingJpeg = jpeg;
    return;
  }
  peer.jpegRendering = true;
  let next: PendingJpeg | null = jpeg;
  try {
    while (next && peers.get(peerId) === peer) {
      const current: PendingJpeg = next;
      peer.pendingJpeg = null;
      if (current.tsUs >= peer.lastJpegTs) {
        const image = await createImageBitmap(new Blob([current.bytes as BlobPart], { type: "image/jpeg" }));
        try {
          draw(peer, image, current.width, current.height);
        } finally {
          image.close();
        }
        peer.lastJpegTs = current.tsUs;
      }
      next = peer.pendingJpeg;
    }
  } catch {
    // A corrupt frame: the next one replaces it.
  } finally {
    peer.jpegRendering = false;
  }
}

async function probe(): Promise<boolean> {
  if (typeof VideoDecoder === "undefined" || typeof EncodedVideoChunk === "undefined") return false;
  try {
    return (await VideoDecoder.isConfigSupported({ codec: DECODER_CODEC })).supported === true;
  } catch {
    return false;
  }
}

function forget(peerId: string) {
  const peer = peers.get(peerId);
  if (!peer) return;
  destroyDecoder(peer);
  peers.delete(peerId);
}

scope.onmessage = ({ data: msg }) => {
  switch (msg.type) {
    case "probe":
      void probe().then((webCodecs) => post({ type: "probe", webCodecs }));
      return;
    case "attach": {
      forget(msg.peerId);
      if (msg.canvas) {
        const ctx = msg.canvas.getContext("2d");
        if (ctx) surfaces.set(msg.canvasId, { canvas: msg.canvas, ctx });
      }
      const surface = surfaces.get(msg.canvasId);
      if (!surface) return;
      peers.set(msg.peerId, {
        canvasId: msg.canvasId,
        ...surface,
        decoder: null,
        awaitingKeyframe: true,
        playoutUs: null,
        syncAt: 0,
        frames: [],
        timer: null,
        jpegRendering: false,
        pendingJpeg: null,
        lastJpegTs: 0,
      });
      return;
    }
    case "detach":
      forget(msg.peerId);
      return;
    case "release":
      surfaces.delete(msg.canvasId);
      for (const [peerId, peer] of peers) if (peer.canvasId === msg.canvasId) forget(peerId);
      return;
    case "h264": {
      const peer = peers.get(msg.peerId);
      if (!peer) return;
      peer.playoutUs = msg.playoutUs;
      peer.syncAt = msg.syncAt;
      decode(msg.peerId, peer, msg.tsUs, msg.key, new Uint8Array(msg.buf, msg.offset, msg.length));
      return;
    }
    case "jpeg": {
      const peer = peers.get(msg.peerId);
      if (!peer) return;
      const bytes = new Uint8Array(msg.buf, msg.offset, msg.length);
      void drawJpeg(msg.peerId, peer, { bytes, width: msg.width, height: msg.height, tsUs: msg.tsUs });
      return;
    }
    case "destroy": {
      const peer = peers.get(msg.peerId);
      if (peer) destroyDecoder(peer);
      return;
    }
    case "destroy-all":
      for (const peer of peers.values()) destroyDecoder(peer);
      return;
    case "resync": {
      const peer = peers.get(msg.peerId);
      if (peer) peer.awaitingKeyframe = true;
    }
  }
};

setInterval(() => {
  if (drawn === 0) return;
  post({ type: "drawn", count: drawn });
  drawn = 0;
}, STATS_INTERVAL_MS);
