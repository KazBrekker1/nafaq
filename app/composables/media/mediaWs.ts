import { invoke } from "@tauri-apps/api/core";
import { decodeServerMessage, encodeReceiveMode, type LayerDemand, type ServerMessage } from "./wsFraming";

// One shared localhost binary WebSocket per call session, carrying all media
// between the WebView and Rust (src-tauri/src/media_ws.rs): no JSON, no
// base64, no Tauri IPC per frame. Receive and capture each hold a role; the
// socket lives (and reconnects with backoff) while any role is held and is
// closed when the last one is released.

/** Delta video frames are dropped while more than this is queued. */
export const VIDEO_BACKPRESSURE_BYTES = 256 * 1024;
/** Audio is dropped (stale) while more than this is queued. */
export const AUDIO_BACKPRESSURE_BYTES = 16 * 1024;
const RECONNECT_MIN_MS = 100;
const RECONNECT_MAX_MS = 2000;

export type MediaWsRole = "receive" | "encode";
export type MediaMessage = Exclude<ServerMessage, { kind: "layer-demand" }>;

interface MediaWsInfo {
  url: string;
  token: string;
}

const roles = new Set<MediaWsRole>();
let ws: WebSocket | null = null;
let connecting = false;
// Bumped whenever the socket is closed on purpose, so a connect that was
// awaiting get_media_ws_info doesn't open a socket nobody wants anymore.
let generation = 0;
let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
let backoffMs = RECONNECT_MIN_MS;
let infoPromise: Promise<MediaWsInfo> | null = null;
let receiveWebCodecs = false;
let mediaHandler: ((message: MediaMessage) => void) | null = null;
let layerDemandHandler: ((demand: LayerDemand) => void) | null = null;
// Rust only reports the demand on changes (and on attach), so a handler
// registered later (capture restart on an open socket) starts from this.
let lastLayerDemand: LayerDemand | null = null;
const openListeners = new Set<() => void>();

function getInfo() {
  infoPromise ??= invoke<MediaWsInfo>("get_media_ws_info");
  return infoPromise;
}

/** Decoded 0x12/0x13/0x16 messages go here (receive side). */
export function setMediaWsMessageHandler(handler: ((message: MediaMessage) => void) | null) {
  mediaHandler = handler;
}

/** 0x15: which simulcast layers to encode, and which need an IDR now.
 *  Replays the current demand (without its one-shot keyframe bits). */
export function setLayerDemandHandler(handler: ((demand: LayerDemand) => void) | null) {
  layerDemandHandler = handler;
  if (handler && lastLayerDemand) handler({ ...lastLayerDemand, highKeyframe: false, lowKeyframe: false });
}

/** Runs on every (re)connect. Returns an unsubscribe function. */
export function onMediaWsOpen(listener: () => void): () => void {
  openListeners.add(listener);
  return () => openListeners.delete(listener);
}

export function acquireMediaWs(role: MediaWsRole) {
  roles.add(role);
  void connect();
}

export function releaseMediaWs(role: MediaWsRole) {
  roles.delete(role);
  if (role === "receive") receiveWebCodecs = false;
  if (roles.size === 0) closeSocket();
}

export function mediaWsOpen(): boolean {
  return ws !== null && ws.readyState === WebSocket.OPEN;
}

/** Resolves true once the socket is open, false after `timeoutMs`. */
export function waitForMediaWsOpen(timeoutMs: number): Promise<boolean> {
  if (mediaWsOpen()) return Promise.resolve(true);
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      unsubscribe();
      resolve(false);
    }, timeoutMs);
    const unsubscribe = onMediaWsOpen(() => {
      clearTimeout(timer);
      unsubscribe();
      resolve(true);
    });
  });
}

/** Tells Rust whether to forward raw H.264 (WebCodecs decode) or JPEG.
 *  Re-sent automatically on every reconnect. */
export function setReceiveWebCodecs(enabled: boolean) {
  receiveWebCodecs = enabled;
  if (mediaWsOpen()) ws!.send(encodeReceiveMode(enabled));
}

/** Sends a 0x01 packet; false when dropped (not open, or stale backlog). */
export function sendAudioPacket(packet: ArrayBuffer): boolean {
  if (!mediaWsOpen() || ws!.bufferedAmount > AUDIO_BACKPRESSURE_BYTES) return false;
  ws!.send(packet);
  return true;
}

/** Sends a 0x02/0x03 packet; deltas are dropped under backpressure (the
 *  caller must then force a keyframe, the receivers' chain is broken). */
export function sendVideoPacket(packet: ArrayBuffer, keyframe: boolean): boolean {
  if (!mediaWsOpen()) return false;
  if (!keyframe && ws!.bufferedAmount > VIDEO_BACKPRESSURE_BYTES) return false;
  ws!.send(packet);
  return true;
}

/** True while a new video frame would only queue behind a backlog. */
export function videoBackpressured(): boolean {
  return !mediaWsOpen() || ws!.bufferedAmount > VIDEO_BACKPRESSURE_BYTES;
}

async function connect() {
  if (ws || connecting || roles.size === 0) return;
  connecting = true;
  const gen = generation;
  try {
    const info = await getInfo();
    if (gen !== generation || roles.size === 0 || ws) return;
    const socket = new WebSocket(`${info.url}/?token=${encodeURIComponent(info.token)}`);
    socket.binaryType = "arraybuffer";
    ws = socket;
    socket.onopen = () => {
      if (ws !== socket) return;
      backoffMs = RECONNECT_MIN_MS;
      socket.send(encodeReceiveMode(receiveWebCodecs));
      for (const listener of [...openListeners]) {
        try { listener(); } catch (e) { console.warn("[media-ws] open listener failed:", e); }
      }
    };
    socket.onmessage = (event) => {
      if (ws !== socket || !(event.data instanceof ArrayBuffer)) return;
      const message = decodeServerMessage(event.data);
      if (!message) return;
      if (message.kind === "layer-demand") {
        const { kind: _, ...demand } = message;
        lastLayerDemand = demand;
        layerDemandHandler?.(demand);
      } else {
        mediaHandler?.(message);
      }
    };
    socket.onclose = () => {
      if (ws !== socket) return;
      ws = null;
      lastLayerDemand = null;
      // The server may have moved (it rebinds on iOS resume): fetch the
      // connection info again on the next attempt.
      infoPromise = null;
      scheduleReconnect();
    };
    socket.onerror = () => {
      // A close event follows; reconnect is handled there.
    };
  } catch (e) {
    console.warn("[media-ws] connect failed:", e);
    infoPromise = null;
    if (gen === generation) scheduleReconnect();
  } finally {
    connecting = false;
    // Closed and re-acquired while get_media_ws_info was pending: the
    // re-acquire's connect() bailed on `connecting`, so start it now.
    if (gen !== generation && roles.size > 0 && !ws) void connect();
  }
}

function scheduleReconnect() {
  if (roles.size === 0 || reconnectTimer) return;
  const delay = backoffMs;
  backoffMs = Math.min(RECONNECT_MAX_MS, backoffMs * 2);
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    void connect();
  }, delay);
}

function closeSocket() {
  generation++;
  infoPromise = null;
  lastLayerDemand = null;
  if (reconnectTimer) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
  backoffMs = RECONNECT_MIN_MS;
  const socket = ws;
  ws = null;
  if (socket) {
    socket.onopen = null;
    socket.onmessage = null;
    socket.onclose = null;
    socket.onerror = null;
    try { socket.close(); } catch {}
  }
}
