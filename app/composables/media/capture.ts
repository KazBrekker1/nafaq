import { invoke } from "@tauri-apps/api/core";
import { ref } from "vue";
import { fitCaptureDimensions, type VideoProfile } from "~/utils/sendQuality";
import { CAPTURE_PROCESSOR_NAME, captureWorkletSource, type CaptureFrameMessage } from "./captureWorklet";
import {
  acquireMediaWs,
  onMediaWsOpen,
  releaseMediaWs,
  sendAudioPacket,
  sendVideoPacket,
  setLayerDemandHandler,
  videoBackpressured,
} from "./mediaWs";
import {
  DEFAULT_PROFILE,
  LOW_PROFILE,
  baseProfile,
  effectiveProfile,
  refreshBaseProfile,
  resolveCaptureDimensions,
} from "./profile";
import {
  bumpCaptureRun,
  createAudioContext,
  currentCaptureRun,
  currentPeerCount,
  ensureCaptureRun,
  keepContextRunning,
  micLevelFromRms,
  resumeWithTimeout,
} from "./shared";
import {
  encodeRgbaFrame,
  H264_HEADER_BYTES,
  nowUs,
  writeAudioHeader,
  writeH264Header,
  type LayerDemand,
  type VideoLayer,
} from "./wsFraming";

// Local capture → localhost media WebSocket (mediaWs.ts):
// - Mic: an AudioWorklet packs 20 ms Int16 frames (resampled to 48 kHz when
//   needed) and reports the RMS for the level meter; sent as 0x01.
// - Camera: two simulcast layers (High: call-size profile, Low: 320×180
//   thumbnail), each captured only while Rust says some peer receives it
//   (0x15). Frames are taken on a Web Worker timer (not rAF, which stops
//   when the window is minimized/occluded), encoded to H.264 in the WebView
//   with WebCodecs (0x02) on every platform that supports it, else uploaded
//   as RGBA for Rust's OpenH264 encoders (0x03).
// Nothing is drawn, encoded or sent while muted or alone in the call.

export const encoding = ref(false);
/** Mic level (0..1) from the capture worklet; null while no mic capture runs. */
export const captureMicLevel = ref<number | null>(null);

// Safety net only: IDRs are otherwise produced on demand (0x15, reconnects).
const KEYFRAME_INTERVAL_MS = 30_000;
const MIC_LEVEL_INTERVAL_MS = 66;
// A tick slightly early (timer jitter) still counts as a frame slot.
const FRAME_INTERVAL_TOLERANCE = 0.85;
// Placeholder Rust video encoder while WebCodecs encodes: init_codecs always
// builds one alongside the audio encoder, so keep it as small as allowed.
const PLACEHOLDER_ENCODER = { width: 160, height: 96, bitrateBps: 50_000, fps: 1 };
// Constrained Baseline 3.1 (decodable by openh264 and every WebCodecs
// decoder); the lowercase variant is what some Android encoders advertise.
const WEB_ENCODER_CODECS = ["avc1.42E01F", "avc1.42001f"];

// ── Gating (mute / alone in the call) ──────────────────────────────

let audioMuted = false;
let videoMuted = false;
let hasPeersOverride: boolean | null = null;

function hasPeers() {
  if (hasPeersOverride !== null) return hasPeersOverride;
  const count = currentPeerCount();
  return count === null || count > 0;
}

export function setCaptureAudioMuted(muted: boolean) {
  audioMuted = muted;
}

export function setCaptureVideoMuted(muted: boolean) {
  // Resume with an IDR: receivers may have dropped their decoder meanwhile.
  if (videoMuted && !muted) forceKeyframes();
  videoMuted = muted;
}

export function setCaptureHasPeers(has: boolean) {
  const before = hasPeers();
  hasPeersOverride = has;
  if (!before && has) forceKeyframes();
}

// ── Simulcast layers ────────────────────────────────────────────────

type Surface = OffscreenCanvas | HTMLCanvasElement;
type Surface2D = OffscreenCanvasRenderingContext2D | CanvasRenderingContext2D;

interface LayerState {
  readonly layer: VideoLayer;
  /** Some peer receives this layer (0x15); nothing is captured otherwise. */
  needed: boolean;
  width: number;
  height: number;
  encoder: VideoEncoder | null;
  encoderConfigKey: string;
  surface: Surface | null;
  surfaceCtx: Surface2D | null;
  surfaceReadback: boolean;
  lastCaptureTime: number;
  lastKeyframeAt: number;
  forceKeyframe: boolean;
}

function newLayer(layer: VideoLayer, { maxWidth, maxHeight }: VideoProfile, needed: boolean): LayerState {
  return {
    layer,
    needed,
    width: maxWidth,
    height: maxHeight,
    encoder: null,
    encoderConfigKey: "",
    surface: null,
    surfaceCtx: null,
    surfaceReadback: false,
    lastCaptureTime: 0,
    lastKeyframeAt: Number.NEGATIVE_INFINITY,
    forceKeyframe: false,
  };
}

// Until Rust reports a demand (it does on every attach), send High only.
const high = newLayer("high", DEFAULT_PROFILE, true);
const low = newLayer("low", LOW_PROFILE, false);
const layers = [high, low] as const;

function layerFps(state: LayerState) {
  return state === high ? targetFps : LOW_PROFILE.fps;
}

function forceKeyframes() {
  high.forceKeyframe = low.forceKeyframe = true;
}

function applyLayerDemand(demand: LayerDemand) {
  const updates = [
    [high, demand.needHigh, demand.highKeyframe],
    [low, demand.needLow, demand.lowKeyframe],
  ] as const;
  for (const [state, need, keyframe] of updates) {
    // A layer (re)starting must open with an IDR.
    if (need && (!state.needed || keyframe)) state.forceKeyframe = true;
    if (!need) closeLayerEncoder(state);
    state.needed = need;
  }
  updateCaptureTimer();
}

// ── Capture state ───────────────────────────────────────────────────

let captureCtx: AudioContext | null = null;
let disposeCaptureKeepAlive: (() => void) | null = null;
let workletNode: AudioWorkletNode | null = null;
let sourceNode: MediaStreamAudioSourceNode | null = null;
let captureSinkNode: GainNode | null = null;
let captureVideoEl: HTMLVideoElement | null = null;
let captureTimer: CaptureTimer | null = null;
let activeCaptureStream: MediaStream | null = null;
let unsubscribeWsOpen: (() => void) | null = null;
let targetFps = DEFAULT_PROFILE.fps;
let lastSourceWidth = 0;
let lastSourceHeight = 0;
let micLevelPeak = 0;
let micLevelAt = 0;
let loggedTickError = false;
// Whether Rust's OpenH264 encoder is sized/rated for real capture (RGBA
// path) or is just the placeholder created while WebCodecs encodes.
let rustVideoEncoderSized = false;
const RUST_ENCODER_RETRY_COOLDOWN_MS = 5_000;
let rustVideoEncoderInFlight: Promise<void> | null = null;
let rustVideoEncoderCooldownUntil = 0;

// Ticks at the fastest needed layer; each layer is gated by its own rate.
// Stopped while no layer is needed.
function captureIntervalMs() {
  const fps = Math.max(high.needed ? targetFps : 0, low.needed ? LOW_PROFILE.fps : 0);
  return fps > 0 ? 1000 / fps : 0;
}

function updateCaptureTimer() {
  captureTimer?.setInterval(captureIntervalMs());
}

// ── Capture timer (Web Worker) ──────────────────────────────────────
// Timers inside a dedicated worker keep firing while the window is
// minimized or occluded, where rAF drops to 0 fps and main-thread timers are
// throttled. Falls back to a main-thread interval if workers are blocked.

interface CaptureTimer {
  setInterval: (ms: number) => void;
  stop: () => void;
}

const TIMER_WORKER_SOURCE = `
let id = null;
onmessage = (event) => {
  if (id !== null) clearInterval(id);
  id = null;
  const ms = event.data;
  if (ms > 0) id = setInterval(() => postMessage(0), ms);
};
`;

function createCaptureTimer(onTick: () => void): CaptureTimer {
  let intervalMs = 0;
  let worker: Worker | null = null;
  let workerUrl: string | null = null;
  let fallbackId: ReturnType<typeof setInterval> | null = null;

  const startFallback = () => {
    if (fallbackId !== null) clearInterval(fallbackId);
    fallbackId = intervalMs > 0 ? setInterval(onTick, intervalMs) : null;
  };
  const dropWorker = () => {
    worker?.terminate();
    worker = null;
    if (workerUrl) URL.revokeObjectURL(workerUrl);
    workerUrl = null;
  };

  if (typeof Worker !== "undefined") {
    try {
      workerUrl = URL.createObjectURL(new Blob([TIMER_WORKER_SOURCE], { type: "application/javascript" }));
      worker = new Worker(workerUrl);
      worker.onmessage = () => onTick();
      worker.onerror = (event) => {
        console.warn("[transport] Capture timer worker failed; using a main-thread timer", event);
        dropWorker();
        startFallback();
      };
    } catch (e) {
      console.warn("[transport] Capture timer worker unavailable; using a main-thread timer", e);
      dropWorker();
    }
  }

  return {
    setInterval(ms: number) {
      const next = ms > 0 ? Math.max(10, Math.round(ms)) : 0;
      if (next === intervalMs) return;
      intervalMs = next;
      if (worker) worker.postMessage(intervalMs);
      else startFallback();
    },
    stop() {
      intervalMs = 0;
      dropWorker();
      if (fallbackId !== null) clearInterval(fallbackId);
      fallbackId = null;
    },
  };
}

// ── Capture surfaces ────────────────────────────────────────────────

function layerSurface(state: LayerState, readback: boolean): Surface2D | null {
  // willReadFrequently keeps the canvas in CPU memory: right for the RGBA
  // path (getImageData every frame), wrong for WebCodecs (GPU → VideoFrame).
  if (state.surface && state.surfaceReadback !== readback) clearLayerSurface(state);
  const { width, height } = state;
  const options: CanvasRenderingContext2DSettings = { willReadFrequently: readback, alpha: false };
  if (!state.surface) {
    if (typeof OffscreenCanvas !== "undefined") {
      const canvas = new OffscreenCanvas(width, height);
      state.surface = canvas;
      state.surfaceCtx = canvas.getContext("2d", options);
    } else {
      const canvas = document.createElement("canvas");
      canvas.width = width;
      canvas.height = height;
      state.surface = canvas;
      state.surfaceCtx = canvas.getContext("2d", options);
    }
    state.surfaceReadback = readback;
  }
  if (state.surface.width !== width) state.surface.width = width;
  if (state.surface.height !== height) state.surface.height = height;
  return state.surfaceCtx;
}

function clearLayerSurface(state: LayerState) {
  state.surface = null;
  state.surfaceCtx = null;
}

function drawContainedVideoFrame(
  ctx: OffscreenCanvasRenderingContext2D | CanvasRenderingContext2D,
  videoEl: HTMLVideoElement,
  targetWidth: number,
  targetHeight: number,
) {
  const sourceWidth = videoEl.videoWidth;
  const sourceHeight = videoEl.videoHeight;
  if (!sourceWidth || !sourceHeight) return false;

  const scale = Math.min(targetWidth / sourceWidth, targetHeight / sourceHeight);
  const drawWidth = sourceWidth * scale;
  const drawHeight = sourceHeight * scale;
  const offsetX = (targetWidth - drawWidth) / 2;
  const offsetY = (targetHeight - drawHeight) / 2;

  // The canvas follows the source aspect, so bars are at most a pixel or two
  // of even-dimension rounding; only paint them when they exist.
  if (offsetX >= 0.5 || offsetY >= 0.5) {
    ctx.fillStyle = "#000";
    ctx.fillRect(0, 0, targetWidth, targetHeight);
  }
  try {
    ctx.drawImage(videoEl, offsetX, offsetY, drawWidth, drawHeight);
    return true;
  } catch {
    return false;
  }
}

// ── WebCodecs encoder ───────────────────────────────────────────────

// Probed once per app session (support doesn't change at runtime).
let webEncoderCodecProbe: Promise<string | null> | null = null;
// This call's WebCodecs codec; null while capture uses the RGBA path.
let webEncoderCodec: string | null = null;
// Failed at runtime in this call: fall back to RGBA until the next call.
let webEncoderFailed = false;

function probeWebEncoderCodec(): Promise<string | null> {
  if (typeof VideoEncoder === "undefined" || typeof VideoFrame === "undefined") return Promise.resolve(null);
  webEncoderCodecProbe ??= (async () => {
    for (const codec of WEB_ENCODER_CODECS) {
      try {
        const support = await VideoEncoder.isConfigSupported({
          codec,
          width: 640,
          height: 360,
          bitrate: DEFAULT_PROFILE.bitrateBps,
          framerate: DEFAULT_PROFILE.fps,
          latencyMode: "realtime",
          avc: { format: "annexb" },
        });
        if (support.supported) return codec;
      } catch {
        // Try the next codec string.
      }
    }
    return null;
  })();
  return webEncoderCodecProbe;
}

async function webEncoderUsable() {
  return !webEncoderFailed && (await probeWebEncoderCodec()) !== null;
}

function usingWebEncoder() {
  return webEncoderCodec !== null && !webEncoderFailed;
}

function layerEncoderConfig(state: LayerState, codec: string): VideoEncoderConfig {
  return {
    codec,
    width: state.width,
    height: state.height,
    bitrate: state === high ? effectiveProfile().bitrateBps : LOW_PROFILE.bitrateBps,
    framerate: layerFps(state),
    latencyMode: "realtime",
    avc: { format: "annexb" },
  };
}

// The layer's WebCodecs encoder: created on first use (a layer nobody
// receives has none) and reconfigured to follow size/profile changes before
// the next frame. Null on the RGBA path.
function layerEncoder(state: LayerState): VideoEncoder | null {
  const codec = webEncoderCodec;
  if (!codec || webEncoderFailed) return null;
  if (state.encoder?.state === "closed") closeLayerEncoder(state);
  const config = layerEncoderConfig(state, codec);
  const key = JSON.stringify(config);
  if (state.encoder && key === state.encoderConfigKey) return state.encoder;
  try {
    if (!state.encoder) {
      const encoder: VideoEncoder = new VideoEncoder({
        output: (chunk) => onEncodedChunk(state, encoder, chunk),
        error: (e) => onWebEncoderError(state, encoder, e),
      });
      state.encoder = encoder;
    }
    state.encoder.configure(config);
    state.encoderConfigKey = key;
    state.forceKeyframe = true;
    return state.encoder;
  } catch (e) {
    console.warn(`[transport] WebCodecs ${state.layer} encoder unavailable; falling back to RGBA uploads`, e);
    failWebEncoders();
    return null;
  }
}

function onEncodedChunk(state: LayerState, encoder: VideoEncoder, chunk: EncodedVideoChunk) {
  if (encoder !== state.encoder) return;
  const keyframe = chunk.type === "key";
  const packet = new Uint8Array(H264_HEADER_BYTES + chunk.byteLength);
  // chunk.timestamp is the VideoFrame timestamp: monotonic µs.
  writeH264Header(packet, chunk.timestamp, keyframe, state.layer);
  chunk.copyTo(packet.subarray(H264_HEADER_BYTES));
  if (!sendVideoPacket(packet.buffer, keyframe)) {
    // A dropped delta breaks this layer's receivers' reference chain.
    state.forceKeyframe = true;
    return;
  }
  if (keyframe) state.lastKeyframeAt = performance.now();
}

function onWebEncoderError(state: LayerState, encoder: VideoEncoder, error: DOMException) {
  if (encoder !== state.encoder) return;
  console.warn(`[transport] WebCodecs ${state.layer} encoder failed; falling back to RGBA uploads`, error);
  failWebEncoders();
}

function failWebEncoders() {
  webEncoderFailed = true;
  for (const state of layers) closeLayerEncoder(state);
  forceKeyframes();
  void ensureRustVideoEncoder();
}

function closeLayerEncoder(state: LayerState) {
  const encoder = state.encoder;
  state.encoder = null;
  state.encoderConfigKey = "";
  if (encoder && encoder.state !== "closed") {
    try { encoder.close(); } catch {}
  }
}

// Cap the High RGBA upload path (no WebCodecs) to 640x360@12fps (~11 MB/s)
// so raw frames don't flood the localhost WebSocket at 720p@24fps (~88 MB/s).
const RGBA_HIGH_CAP = { maxWidth: 640, maxHeight: 360, fps: 12, bitrateBps: 400_000 };

function activeHighProfile(): VideoProfile {
  const p = effectiveProfile();
  if (usingWebEncoder()) return p;
  return {
    bitrateBps: Math.min(p.bitrateBps, RGBA_HIGH_CAP.bitrateBps),
    fps: Math.min(p.fps, RGBA_HIGH_CAP.fps),
    maxWidth: Math.min(p.maxWidth, RGBA_HIGH_CAP.maxWidth),
    maxHeight: Math.min(p.maxHeight, RGBA_HIGH_CAP.maxHeight),
  };
}

// The RGBA path needs Rust's encoder at the real size and rate (initCodecs
// only built a placeholder if WebCodecs was expected to encode).
async function ensureRustVideoEncoder() {
  if (rustVideoEncoderSized) return;
  if (rustVideoEncoderInFlight) return rustVideoEncoderInFlight;
  if (performance.now() < rustVideoEncoderCooldownUntil) return;
  const cap = activeHighProfile();
  const { width, height } = lastSourceWidth > 0
    ? fitCaptureDimensions(lastSourceWidth, lastSourceHeight, cap)
    : resolveCaptureDimensions(activeCaptureStream, cap);
  high.width = width;
  high.height = height;
  targetFps = cap.fps;
  updateCaptureTimer();
  rustVideoEncoderInFlight = invoke("reinit_video_encoder_with_config", {
    width: high.width,
    height: high.height,
    bitrateBps: Math.min(baseProfile.bitrateBps, RGBA_HIGH_CAP.bitrateBps),
    fps: Math.min(baseProfile.fps, RGBA_HIGH_CAP.fps),
  }).then(() => {
    rustVideoEncoderSized = true;
    rustVideoEncoderCooldownUntil = 0;
  }).catch((e) => {
    rustVideoEncoderSized = false;
    rustVideoEncoderCooldownUntil = performance.now() + RUST_ENCODER_RETRY_COOLDOWN_MS;
    console.warn("[transport] reinit_video_encoder_with_config failed:", e);
  }).finally(() => {
    rustVideoEncoderInFlight = null;
  });
  await rustVideoEncoderInFlight;
}

// ── Capture loop ────────────────────────────────────────────────────

async function setCaptureDimensions(width: number, height: number) {
  if (width === high.width && height === high.height) return;
  high.width = width;
  high.height = height;
  high.forceKeyframe = true;
  // WebCodecs reconfigures on the next frame; a placeholder Rust encoder is
  // sized when (if ever) the RGBA path needs it.
  if (usingWebEncoder() || !rustVideoEncoderSized) return;
  // Keeps the encoder's bitrate/fps profile; only the resolution changes.
  await invoke("reinit_video_encoder", { width, height }).catch((e) => {
    console.warn("[transport] reinit_video_encoder failed:", e);
  });
}

function setLowDimensions({ width, height }: { width: number; height: number }) {
  if (width === low.width && height === low.height) return;
  low.width = width;
  low.height = height;
  low.forceKeyframe = true;
}

// The camera's real frame size can change mid-call (Android rotation,
// device switch): re-fit the capture size instead of letterboxing.
function trackSourceDimensions(videoEl: HTMLVideoElement) {
  const sourceWidth = videoEl.videoWidth;
  const sourceHeight = videoEl.videoHeight;
  if (!sourceWidth || !sourceHeight) return;
  if (sourceWidth === lastSourceWidth && sourceHeight === lastSourceHeight) return;
  lastSourceWidth = sourceWidth;
  lastSourceHeight = sourceHeight;
  const { width, height } = fitCaptureDimensions(sourceWidth, sourceHeight, activeHighProfile());
  void setCaptureDimensions(width, height);
  setLowDimensions(fitCaptureDimensions(sourceWidth, sourceHeight, LOW_PROFILE));
}

// Straight from the <video> when the layer runs at the source size (no
// blit), else scaled through the layer's canvas.
function layerVideoFrame(state: LayerState, videoEl: HTMLVideoElement, tsUs: number): VideoFrame | null {
  if (state.width === videoEl.videoWidth && state.height === videoEl.videoHeight) {
    try {
      const frame = new VideoFrame(videoEl, { timestamp: tsUs });
      // Rotation metadata (some mobile cameras) isn't honored by every
      // encoder: let the canvas apply it instead.
      const rotated = !!(frame as VideoFrame & { rotation?: number }).rotation;
      if (!rotated && frame.displayWidth === state.width && frame.displayHeight === state.height) return frame;
      frame.close();
    } catch {
      // Not ready as a frame source yet: draw instead.
    }
  }
  const ctx = layerSurface(state, false);
  if (!ctx || !state.surface || !drawContainedVideoFrame(ctx, videoEl, state.width, state.height)) return null;
  return new VideoFrame(state.surface, { timestamp: tsUs });
}

function captureLayer(state: LayerState, videoEl: HTMLVideoElement, now: number, tsUs: number) {
  const encoder = layerEncoder(state);
  // One frame in flight: skip rather than queue behind a slow encoder.
  if (encoder && encoder.encodeQueueSize > 1) return;
  const keyframe = state.forceKeyframe || now - state.lastKeyframeAt >= KEYFRAME_INTERVAL_MS;
  if (encoder) {
    const frame = layerVideoFrame(state, videoEl, tsUs);
    if (!frame) return;
    state.lastCaptureTime = now;
    try {
      encoder.encode(frame, { keyFrame: keyframe });
    } finally {
      frame.close();
    }
  } else {
    if (!rustVideoEncoderSized) void ensureRustVideoEncoder();
    const { width, height } = state;
    const ctx = layerSurface(state, true);
    if (!ctx || !drawContainedVideoFrame(ctx, videoEl, width, height)) return;
    state.lastCaptureTime = now;
    const { data } = ctx.getImageData(0, 0, width, height);
    // Dropped before encoding: no chain broken, keep any keyframe request.
    if (!sendVideoPacket(encodeRgbaFrame(width, height, keyframe, tsUs, data, state.layer), keyframe)) return;
  }
  if (keyframe) {
    state.forceKeyframe = false;
    state.lastKeyframeAt = now;
  }
}

function captureTick(token: number) {
  if (token !== currentCaptureRun() || !encoding.value) return;
  const videoEl = captureVideoEl;
  if (!videoEl) return;
  // Muted or alone: no draw, no readback, no encode, no send.
  if (videoMuted || !hasPeers()) return;
  // Socket down or backlogged: a new frame would only add latency.
  if (videoBackpressured()) return;
  if (videoEl.readyState < HTMLMediaElement.HAVE_CURRENT_DATA) return;
  const now = performance.now();
  trackSourceDimensions(videoEl);
  const tsUs = Math.round(now * 1000);
  for (const state of layers) {
    const intervalMs = 1000 / Math.max(1, layerFps(state));
    if (state.needed && now - state.lastCaptureTime >= intervalMs * FRAME_INTERVAL_TOLERANCE) {
      captureLayer(state, videoEl, now, tsUs);
    }
  }
}

function onCaptureFrame(token: number, message: CaptureFrameMessage) {
  if (token !== currentCaptureRun()) return;
  const now = performance.now();
  micLevelPeak = Math.max(micLevelPeak, message.rms);
  if (now - micLevelAt >= MIC_LEVEL_INTERVAL_MS) {
    const level = audioMuted ? 0 : micLevelFromRms(micLevelPeak);
    if (captureMicLevel.value !== level) captureMicLevel.value = level;
    micLevelPeak = 0;
    micLevelAt = now;
  }
  if (audioMuted || !hasPeers()) return;
  writeAudioHeader(message.packet, nowUs());
  sendAudioPacket(message.packet);
}

// ── Capture lifecycle ───────────────────────────────────────────────

export async function initCodecs(stream?: MediaStream | null) {
  refreshBaseProfile(); // settings may have changed since the last call
  const { width, height } = resolveCaptureDimensions(stream);
  high.width = width;
  high.height = height;
  setLowDimensions(resolveCaptureDimensions(stream, LOW_PROFILE));
  targetFps = effectiveProfile().fps;
  const hasVideo = (stream?.getVideoTracks().length ?? 0) > 0;
  // WebCodecs will encode (or there's no camera): Rust only needs its Opus
  // encoder, so its (unused) OpenH264 encoder stays a tiny placeholder.
  if (!hasVideo || await webEncoderUsable()) {
    try {
      await invoke("init_codecs", PLACEHOLDER_ENCODER);
      rustVideoEncoderSized = false;
      return;
    } catch (e) {
      console.warn("[transport] init_codecs (placeholder video encoder) failed; using full size:", e);
    }
  }
  // Encoder runs at the (user-capped) call-size profile; the backend's
  // quality controller lowers bitrate/fps from there at runtime.
  await invoke("init_codecs", {
    width,
    height,
    bitrateBps: baseProfile.bitrateBps,
    fps: baseProfile.fps,
  });
  rustVideoEncoderSized = true;
}

export async function startSending(stream: MediaStream) {
  if (encoding.value) return;
  encoding.value = true;
  activeCaptureStream = stream;
  const token = currentCaptureRun();

  setLayerDemandHandler(applyLayerDemand);
  // Frames sent while the socket was down never arrived: restart the
  // receivers' chains with an IDR.
  unsubscribeWsOpen = onMediaWsOpen(forceKeyframes);
  acquireMediaWs("encode");

  try {
    await startSendingInner(stream, token);
  } catch (error) {
    // Torn down mid-setup (stop/restart): that teardown already released
    // this run's resources, and anything global now belongs to a newer run.
    if (token !== currentCaptureRun()) return;
    // Release everything the partial setup created (capture AudioContext,
    // off-screen video element, worklet) — otherwise a failed start leaks
    // them and blocks the next attempt.
    teardownCapture();
    throw error;
  }
}

async function startSendingInner(stream: MediaStream, token: number) {
  const audioTrack = stream.getAudioTracks()[0];
  if (audioTrack) {
    const ctx = createAudioContext(48_000);
    captureCtx = ctx;
    const keepAlive = keepContextRunning(ctx, "capture");
    disposeCaptureKeepAlive = keepAlive.dispose;
    const resumed = await resumeWithTimeout(ctx);
    ensureCaptureRun(token);
    if (!resumed) {
      // Don't fail (or hang) the call: capture starts on the next gesture.
      console.warn("[transport] Microphone capture is waiting for user interaction");
      keepAlive.resumeOnGesture();
    }
    const blobUrl = URL.createObjectURL(
      new Blob([captureWorkletSource()], { type: "application/javascript" }),
    );
    try {
      await ctx.audioWorklet.addModule(blobUrl);
    } finally {
      URL.revokeObjectURL(blobUrl);
    }
    ensureCaptureRun(token);

    sourceNode = ctx.createMediaStreamSource(new MediaStream([audioTrack]));
    // Explicit mono: a stereo mic is downmixed rather than losing a channel.
    workletNode = new AudioWorkletNode(ctx, CAPTURE_PROCESSOR_NAME, {
      numberOfInputs: 1,
      numberOfOutputs: 1,
      outputChannelCount: [1],
      channelCount: 1,
      channelCountMode: "explicit",
      channelInterpretation: "speakers",
    });
    // Silent sink so every engine keeps pulling the worklet.
    captureSinkNode = ctx.createGain();
    captureSinkNode.gain.value = 0;
    workletNode.port.onmessage = (event: MessageEvent<CaptureFrameMessage>) => onCaptureFrame(token, event.data);
    sourceNode.connect(workletNode);
    workletNode.connect(captureSinkNode);
    captureSinkNode.connect(ctx.destination);
    micLevelPeak = 0;
    micLevelAt = 0;
    captureMicLevel.value = 0;
  }

  const videoTrack = stream.getVideoTracks()[0];
  if (videoTrack) {
    if (captureVideoEl) {
      captureVideoEl.pause();
      captureVideoEl.srcObject = null;
      // Detach the old element too, or it stays orphaned in the DOM forever.
      captureVideoEl.remove();
    }
    const videoEl = document.createElement("video");
    captureVideoEl = videoEl;
    videoEl.srcObject = stream;
    videoEl.muted = true;
    videoEl.playsInline = true;
    videoEl.preload = "auto";
    // Off-screen but with a real render size so WebKit keeps decoding and
    // updates readyState properly.
    videoEl.style.cssText = "position:fixed;left:-9999px;top:-9999px;width:640px;height:360px;pointer-events:none;z-index:-1";
    document.body.appendChild(videoEl);

    // Encoders are created per layer on first use (captureLayer).
    const codec = webEncoderFailed ? null : await probeWebEncoderCodec();
    ensureCaptureRun(token);
    webEncoderCodec = codec;
    forceKeyframes();
    if (!codec) await ensureRustVideoEncoder();
    ensureCaptureRun(token);

    captureTimer = createCaptureTimer(() => {
      try {
        captureTick(token);
      } catch (e) {
        if (!loggedTickError) {
          loggedTickError = true;
          console.warn("[transport] Capture frame failed:", e);
        }
      }
    });
    updateCaptureTimer();

    videoEl.play().catch((error) => {
      console.warn("[transport] Failed to start capture video element.", error);
    });
  }
}

// Point capture (and the encoder, when the base profile changed) at
// base profile + controller level.
export async function applyCaptureProfile({ rebuildEncoder }: { rebuildEncoder: boolean }) {
  const profile = activeHighProfile();
  targetFps = profile.fps;
  updateCaptureTimer();
  const { width, height } = lastSourceWidth > 0
    ? fitCaptureDimensions(lastSourceWidth, lastSourceHeight, profile)
    : resolveCaptureDimensions(activeCaptureStream, profile);
  // WebCodecs picks up size, bitrate and fps on the next frame.
  if (!rebuildEncoder || usingWebEncoder() || !rustVideoEncoderSized) {
    await setCaptureDimensions(width, height);
    return;
  }
  high.width = width;
  high.height = height;
  high.forceKeyframe = true;
  await invoke("reinit_video_encoder_with_config", {
    width,
    height,
    bitrateBps: Math.min(baseProfile.bitrateBps, RGBA_HIGH_CAP.bitrateBps),
    fps: Math.min(baseProfile.fps, RGBA_HIGH_CAP.fps),
  }).catch((e) => {
    console.warn("[transport] reinit_video_encoder_with_config failed:", e);
  });
}

export function teardownCapture() {
  bumpCaptureRun();
  encoding.value = false;
  setLayerDemandHandler(null);
  for (const state of layers) {
    closeLayerEncoder(state);
    clearLayerSurface(state);
    state.lastCaptureTime = 0;
    state.lastKeyframeAt = Number.NEGATIVE_INFINITY;
    state.forceKeyframe = false;
  }
  // Defaults until the next handler registration replays the demand.
  high.needed = true;
  low.needed = false;
  webEncoderCodec = null;
  captureTimer?.stop();
  captureTimer = null;
  unsubscribeWsOpen?.();
  unsubscribeWsOpen = null;
  releaseMediaWs("encode");
  activeCaptureStream = null;
  if (workletNode) {
    workletNode.port.onmessage = null;
    workletNode.disconnect();
    workletNode = null;
  }
  if (sourceNode) {
    sourceNode.disconnect();
    sourceNode = null;
  }
  if (captureSinkNode) {
    captureSinkNode.disconnect();
    captureSinkNode = null;
  }
  disposeCaptureKeepAlive?.();
  disposeCaptureKeepAlive = null;
  if (captureCtx) {
    captureCtx.close().catch(() => {});
    captureCtx = null;
  }
  if (captureVideoEl) {
    captureVideoEl.pause();
    captureVideoEl.srcObject = null;
    captureVideoEl.remove();
    captureVideoEl = null;
  }
  captureMicLevel.value = null;
  lastSourceWidth = 0;
  lastSourceHeight = 0;
  loggedTickError = false;
}

export async function restartSending(getStream: () => MediaStream) {
  teardownCapture();
  const token = currentCaptureRun();
  await initCodecs(getStream());
  if (token !== currentCaptureRun()) return; // stopped meanwhile
  await startSending(getStream());
}

// Per-call capture settings back to defaults (after teardownCapture). Mute
// state belongs to useMedia and is left alone.
export function resetCaptureState() {
  targetFps = DEFAULT_PROFILE.fps;
  webEncoderFailed = false;
  hasPeersOverride = null;
  rustVideoEncoderSized = false;
  rustVideoEncoderInFlight = null;
  rustVideoEncoderCooldownUntil = 0;
}
