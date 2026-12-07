import { ref } from "vue";
import { fitCaptureDimensions } from "~/utils/sendQuality";
import { CAPTURE_PROCESSOR_NAME, captureWorkletSource, type CaptureFrameMessage } from "./captureWorklet";
import {
  acquireMediaWs,
  onMediaWsOpen,
  releaseMediaWs,
  sendAudioPacket,
  sendVideoPacket,
  setKeyframeRequestHandler,
  videoBackpressured,
} from "./mediaWs";
import {
  DEFAULT_PROFILE,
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
  invokePromise,
  keepContextRunning,
  micLevelFromRms,
  resumeWithTimeout,
} from "./shared";
import { encodeRgbaFrame, H264_HEADER_BYTES, nowUs, writeAudioHeader, writeH264Header } from "./wsFraming";

// Local capture → localhost media WebSocket (mediaWs.ts):
// - Mic: an AudioWorklet packs 20 ms Int16 frames (resampled to 48 kHz when
//   needed) and reports the RMS for the level meter; sent as 0x01.
// - Camera: frames drawn to a canvas on a Web Worker timer (not rAF, which
//   stops when the window is minimized/occluded), encoded to H.264 in the
//   WebView with WebCodecs (0x02) on every platform that supports it, else
//   uploaded as RGBA for Rust's OpenH264 encoder (0x03).
// Nothing is drawn, encoded or sent while muted or alone in the call.

export const encoding = ref(false);
/** Mic level (0..1) from the capture worklet; null while no mic capture runs. */
export const captureMicLevel = ref<number | null>(null);

const KEYFRAME_INTERVAL_MS = 4000;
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
let forceKeyframe = false;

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
  if (videoMuted && !muted) forceKeyframe = true;
  videoMuted = muted;
}

export function setCaptureHasPeers(has: boolean) {
  const before = hasPeers();
  hasPeersOverride = has;
  if (!before && has) forceKeyframe = true;
}

/** Make the next captured frame an IDR (0x14 from Rust, reconnects, …). */
export function requestLocalKeyframe() {
  forceKeyframe = true;
}

// ── Capture state ───────────────────────────────────────────────────

let captureCtx: AudioContext | null = null;
let disposeCaptureKeepAlive: (() => void) | null = null;
let workletNode: AudioWorkletNode | null = null;
let sourceNode: MediaStreamAudioSourceNode | null = null;
let captureSinkNode: GainNode | null = null;
let captureVideoEl: HTMLVideoElement | null = null;
let captureTimer: CaptureTimer | null = null;
let captureCanvas: OffscreenCanvas | HTMLCanvasElement | null = null;
let captureCanvasCtx: OffscreenCanvasRenderingContext2D | CanvasRenderingContext2D | null = null;
let captureCanvasReadback = false;
let activeCaptureStream: MediaStream | null = null;
let unsubscribeWsOpen: (() => void) | null = null;
let currentWidth = 640;
let currentHeight = 360;
let targetFps = DEFAULT_PROFILE.fps;
let lastSourceWidth = 0;
let lastSourceHeight = 0;
let lastCaptureTime = 0;
let lastKeyframeAt = Number.NEGATIVE_INFINITY;
let micLevelPeak = 0;
let micLevelAt = 0;
let loggedTickError = false;
// Whether Rust's OpenH264 encoder is sized/rated for real capture (RGBA
// path) or is just the placeholder created while WebCodecs encodes.
let rustVideoEncoderSized = false;

function frameIntervalMs() {
  return 1000 / Math.max(1, targetFps);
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
      const next = Math.max(10, Math.round(ms));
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

// ── Capture surface ─────────────────────────────────────────────────

function ensureCaptureSurface(width: number, height: number, readback: boolean) {
  // willReadFrequently keeps the canvas in CPU memory: right for the RGBA
  // path (getImageData every frame), wrong for WebCodecs (GPU → VideoFrame).
  if (captureCanvas && captureCanvasReadback !== readback) clearCaptureSurface();
  const options: CanvasRenderingContext2DSettings = { willReadFrequently: readback, alpha: false };
  if (!captureCanvas) {
    if (typeof OffscreenCanvas !== "undefined") {
      captureCanvas = new OffscreenCanvas(width, height);
      captureCanvasCtx = captureCanvas.getContext("2d", options);
    } else {
      captureCanvas = document.createElement("canvas");
      captureCanvas.width = width;
      captureCanvas.height = height;
      captureCanvasCtx = captureCanvas.getContext("2d", options);
    }
    captureCanvasReadback = readback;
  }
  if (captureCanvas.width !== width) captureCanvas.width = width;
  if (captureCanvas.height !== height) captureCanvas.height = height;
  return captureCanvasCtx;
}

function clearCaptureSurface() {
  captureCanvas = null;
  captureCanvasCtx = null;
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
let webEncoder: VideoEncoder | null = null;
let webEncoderCodec: string | null = null;
let webEncoderConfigKey = "";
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

function webEncoderConfig(codec: string): VideoEncoderConfig {
  return {
    codec,
    width: currentWidth,
    height: currentHeight,
    bitrate: effectiveProfile().bitrateBps,
    framerate: targetFps,
    latencyMode: "realtime",
    avc: { format: "annexb" },
  };
}

function onEncodedChunk(encoder: VideoEncoder, chunk: EncodedVideoChunk) {
  if (encoder !== webEncoder) return;
  const keyframe = chunk.type === "key";
  const packet = new Uint8Array(H264_HEADER_BYTES + chunk.byteLength);
  // chunk.timestamp is the VideoFrame timestamp: monotonic µs.
  writeH264Header(packet, chunk.timestamp, keyframe);
  chunk.copyTo(packet.subarray(H264_HEADER_BYTES));
  if (!sendVideoPacket(packet.buffer, keyframe)) {
    // A dropped delta breaks every receiver's reference chain.
    forceKeyframe = true;
    return;
  }
  if (keyframe) lastKeyframeAt = performance.now();
}

function onWebEncoderError(encoder: VideoEncoder, error: DOMException) {
  if (encoder !== webEncoder) return;
  console.warn("[transport] WebCodecs encoder failed; falling back to RGBA uploads", error);
  webEncoderFailed = true;
  closeWebEncoder();
  forceKeyframe = true;
  void ensureRustVideoEncoder();
}

async function setupWebEncoder(token: number): Promise<boolean> {
  if (webEncoder) return true;
  if (webEncoderFailed) return false;
  const codec = await probeWebEncoderCodec();
  // Capture was torn down meanwhile — don't install an orphan encoder.
  if (token !== currentCaptureRun() || !codec) return false;
  try {
    const config = webEncoderConfig(codec);
    const encoder: VideoEncoder = new VideoEncoder({
      output: (chunk) => onEncodedChunk(encoder, chunk),
      error: (e) => onWebEncoderError(encoder, e),
    });
    webEncoder = encoder;
    encoder.configure(config);
    webEncoderCodec = codec;
    webEncoderConfigKey = JSON.stringify(config);
    forceKeyframe = true;
    return true;
  } catch (e) {
    console.warn("[transport] WebCodecs encoder unavailable", e);
    closeWebEncoder();
    webEncoderFailed = true;
    return false;
  }
}

// Follows capture size and profile changes (applied before the next frame).
function reconfigureWebEncoder() {
  if (!webEncoder || webEncoder.state !== "configured" || !webEncoderCodec) return;
  const config = webEncoderConfig(webEncoderCodec);
  const key = JSON.stringify(config);
  if (key === webEncoderConfigKey) return;
  try {
    webEncoder.configure(config);
    webEncoderConfigKey = key;
    forceKeyframe = true;
  } catch (e) {
    console.warn("[transport] WebCodecs encoder reconfigure failed", e);
  }
}

function closeWebEncoder() {
  const encoder = webEncoder;
  webEncoder = null;
  webEncoderCodec = null;
  webEncoderConfigKey = "";
  if (encoder && encoder.state !== "closed") {
    try { encoder.close(); } catch {}
  }
}

// The RGBA path needs Rust's encoder at the real size and rate (initCodecs
// only built a placeholder if WebCodecs was expected to encode).
async function ensureRustVideoEncoder() {
  if (rustVideoEncoderSized) return;
  rustVideoEncoderSized = true;
  const invoke = await invokePromise;
  await invoke("reinit_video_encoder_with_config", {
    width: currentWidth,
    height: currentHeight,
    bitrateBps: baseProfile.bitrateBps,
    fps: baseProfile.fps,
  }).catch((e) => {
    rustVideoEncoderSized = false;
    console.warn("[transport] reinit_video_encoder_with_config failed:", e);
  });
}

// ── Capture loop ────────────────────────────────────────────────────

async function setCaptureDimensions(width: number, height: number) {
  if (width === currentWidth && height === currentHeight) return;
  currentWidth = width;
  currentHeight = height;
  forceKeyframe = true;
  // WebCodecs reconfigures on the next frame; a placeholder Rust encoder is
  // sized when (if ever) the RGBA path needs it.
  if (webEncoder || !rustVideoEncoderSized) return;
  const invoke = await invokePromise;
  // Keeps the encoder's bitrate/fps profile; only the resolution changes.
  await invoke("reinit_video_encoder", { width, height }).catch((e) => {
    console.warn("[transport] reinit_video_encoder failed:", e);
  });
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
  const { width, height } = fitCaptureDimensions(sourceWidth, sourceHeight, effectiveProfile());
  void setCaptureDimensions(width, height);
}

function captureTick(token: number) {
  if (token !== currentCaptureRun() || !encoding.value) return;
  const videoEl = captureVideoEl;
  if (!videoEl) return;
  // Muted or alone: no draw, no readback, no encode, no send.
  if (videoMuted || !hasPeers()) return;
  // Socket down or backlogged: a new frame would only add latency.
  if (videoBackpressured()) return;
  const now = performance.now();
  if (now - lastCaptureTime < frameIntervalMs() * FRAME_INTERVAL_TOLERANCE) return;
  if (videoEl.readyState < HTMLMediaElement.HAVE_CURRENT_DATA) return;
  const encoder = webEncoder && webEncoder.state === "configured" ? webEncoder : null;
  // One frame in flight: skip rather than queue behind a slow encoder.
  if (encoder && encoder.encodeQueueSize > 1) return;

  trackSourceDimensions(videoEl);
  if (encoder) reconfigureWebEncoder();
  const width = currentWidth;
  const height = currentHeight;
  const ctx = ensureCaptureSurface(width, height, !encoder);
  if (!ctx || !captureCanvas || !drawContainedVideoFrame(ctx, videoEl, width, height)) return;
  lastCaptureTime = now;

  const keyframe = forceKeyframe || now - lastKeyframeAt >= KEYFRAME_INTERVAL_MS;
  const tsUs = Math.round(now * 1000);
  if (encoder) {
    const frame = new VideoFrame(captureCanvas, { timestamp: tsUs });
    try {
      encoder.encode(frame, { keyFrame: keyframe });
    } finally {
      frame.close();
    }
  } else {
    if (!rustVideoEncoderSized) void ensureRustVideoEncoder();
    const { data } = ctx.getImageData(0, 0, width, height);
    // Dropped before encoding: no chain broken, keep any keyframe request.
    if (!sendVideoPacket(encodeRgbaFrame(width, height, keyframe, tsUs, data), keyframe)) return;
  }
  if (keyframe) {
    forceKeyframe = false;
    lastKeyframeAt = now;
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
  const invoke = await invokePromise;
  refreshBaseProfile(); // settings may have changed since the last call
  const { width, height } = resolveCaptureDimensions(stream);
  currentWidth = width;
  currentHeight = height;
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

  setKeyframeRequestHandler(() => {
    forceKeyframe = true;
  });
  // Frames sent while the socket was down never arrived: restart the
  // receivers' chains with an IDR.
  unsubscribeWsOpen = onMediaWsOpen(() => {
    forceKeyframe = true;
  });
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

    if (!(await setupWebEncoder(token))) {
      ensureCaptureRun(token);
      await ensureRustVideoEncoder();
    }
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
    captureTimer.setInterval(frameIntervalMs());

    videoEl.play().catch((error) => {
      console.warn("[transport] Failed to start capture video element.", error);
    });
  }
}

// Point capture (and the encoder, when the base profile changed) at
// base profile + controller level.
export async function applyCaptureProfile({ rebuildEncoder }: { rebuildEncoder: boolean }) {
  const profile = effectiveProfile();
  targetFps = profile.fps;
  captureTimer?.setInterval(frameIntervalMs());
  const { width, height } = lastSourceWidth > 0
    ? fitCaptureDimensions(lastSourceWidth, lastSourceHeight, profile)
    : resolveCaptureDimensions(activeCaptureStream, profile);
  // WebCodecs picks up size, bitrate and fps on the next frame.
  if (!rebuildEncoder || webEncoder || !rustVideoEncoderSized) {
    await setCaptureDimensions(width, height);
    return;
  }
  currentWidth = width;
  currentHeight = height;
  forceKeyframe = true;
  const invoke = await invokePromise;
  await invoke("reinit_video_encoder_with_config", {
    width,
    height,
    bitrateBps: baseProfile.bitrateBps,
    fps: baseProfile.fps,
  }).catch((e) => {
    console.warn("[transport] reinit_video_encoder_with_config failed:", e);
  });
}

export function teardownCapture() {
  bumpCaptureRun();
  encoding.value = false;
  closeWebEncoder();
  captureTimer?.stop();
  captureTimer = null;
  setKeyframeRequestHandler(null);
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
  clearCaptureSurface();
  captureMicLevel.value = null;
  lastSourceWidth = 0;
  lastSourceHeight = 0;
  lastCaptureTime = 0;
  lastKeyframeAt = Number.NEGATIVE_INFINITY;
  forceKeyframe = false;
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
}
