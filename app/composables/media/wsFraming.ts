// Binary framing for the localhost media WebSocket (src-tauri/src/media_ws.rs).
// All multi-byte integers are little-endian. Pure functions only (no Tauri,
// no DOM) so they can be unit-tested and shared by capture and receive.
//
// Client → Rust:
//   0x01 [ts_us u64][pcm i16…]                     20 ms mono 48 kHz PCM
//   0x02 [ts_us u64][flags u8: bit0 key][h264…]     WebCodecs-encoded frame
//   0x03 [w u16][h u16][flags u8: bit0 force kf][ts_us u64][rgba…]
//   0x04 [enabled u8]                               1 = raw H.264 (0x12), 0 = JPEG (0x13)
// Rust → client:
//   0x11 [peer_len u8][peer][ts_us u64][pcm i16…]
//   0x12 [peer_len u8][peer][ts_us u64][flags u8: bit0 key][h264…]
//   0x13 [peer_len u8][peer][ts_us u64][w u16][h u16][jpeg…]
//   0x14 [0x01]                                     keyframe requested

export const MSG_AUDIO_IN = 0x01;
export const MSG_H264_IN = 0x02;
export const MSG_RGBA_IN = 0x03;
export const MSG_RECEIVE_MODE = 0x04;
export const MSG_AUDIO_OUT = 0x11;
export const MSG_H264_OUT = 0x12;
export const MSG_JPEG_OUT = 0x13;
export const MSG_KEYFRAME_REQUESTED = 0x14;

/** 960 samples = 20 ms at 48 kHz. */
export const AUDIO_FRAME_SAMPLES = 960;
export const AUDIO_HEADER_BYTES = 1 + 8;
export const AUDIO_PACKET_BYTES = AUDIO_HEADER_BYTES + AUDIO_FRAME_SAMPLES * 2;
export const H264_HEADER_BYTES = 1 + 8 + 1;
export const RGBA_HEADER_BYTES = 1 + 2 + 2 + 1 + 8;

const TWO_POW_32 = 2 ** 32;

/** Writes a non-negative integer (< 2^53) as u64 LE without BigInt. */
export function writeU64(view: DataView, offset: number, value: number) {
  const v = Math.max(0, Math.floor(value));
  view.setUint32(offset, v % TWO_POW_32, true);
  view.setUint32(offset + 4, Math.floor(v / TWO_POW_32), true);
}

export function readU64(view: DataView, offset: number): number {
  return view.getUint32(offset, true) + view.getUint32(offset + 4, true) * TWO_POW_32;
}

/** Monotonic capture timestamp in microseconds. */
export function nowUs(): number {
  return Math.round(performance.now() * 1000);
}

function viewOf(buf: ArrayBuffer | Uint8Array) {
  return buf instanceof Uint8Array
    ? new DataView(buf.buffer, buf.byteOffset, buf.byteLength)
    : new DataView(buf);
}

/** Fills the 9-byte 0x01 header of a packet whose PCM already sits at
 *  offset AUDIO_HEADER_BYTES (the capture worklet produces such packets). */
export function writeAudioHeader(packet: ArrayBuffer | Uint8Array, tsUs: number) {
  const view = viewOf(packet);
  view.setUint8(0, MSG_AUDIO_IN);
  writeU64(view, 1, tsUs);
}

export function encodeAudioFrame(tsUs: number, pcm: Int16Array): ArrayBuffer {
  const packet = new ArrayBuffer(AUDIO_HEADER_BYTES + pcm.length * 2);
  const view = new DataView(packet);
  writeAudioHeader(packet, tsUs);
  for (let i = 0; i < pcm.length; i++) view.setInt16(AUDIO_HEADER_BYTES + i * 2, pcm[i]!, true);
  return packet;
}

/** Fills the 10-byte 0x02 header; the H.264 payload goes at H264_HEADER_BYTES. */
export function writeH264Header(packet: ArrayBuffer | Uint8Array, tsUs: number, keyframe: boolean) {
  const view = viewOf(packet);
  view.setUint8(0, MSG_H264_IN);
  writeU64(view, 1, tsUs);
  view.setUint8(9, keyframe ? 1 : 0);
}

export function encodeH264Frame(tsUs: number, keyframe: boolean, data: Uint8Array): ArrayBuffer {
  const packet = new Uint8Array(H264_HEADER_BYTES + data.byteLength);
  writeH264Header(packet, tsUs, keyframe);
  packet.set(data, H264_HEADER_BYTES);
  return packet.buffer;
}

export function encodeRgbaFrame(
  width: number,
  height: number,
  forceKeyframe: boolean,
  tsUs: number,
  rgba: Uint8Array | Uint8ClampedArray,
): ArrayBuffer {
  const packet = new Uint8Array(RGBA_HEADER_BYTES + rgba.byteLength);
  const view = new DataView(packet.buffer);
  view.setUint8(0, MSG_RGBA_IN);
  view.setUint16(1, width, true);
  view.setUint16(3, height, true);
  view.setUint8(5, forceKeyframe ? 1 : 0);
  writeU64(view, 6, tsUs);
  packet.set(rgba, RGBA_HEADER_BYTES);
  return packet.buffer;
}

export function encodeReceiveMode(webCodecs: boolean): Uint8Array {
  return new Uint8Array([MSG_RECEIVE_MODE, webCodecs ? 1 : 0]);
}

export type ServerMessage =
  | { kind: "audio"; peerId: string; tsUs: number; pcm: Int16Array }
  | { kind: "h264"; peerId: string; tsUs: number; keyframe: boolean; data: Uint8Array }
  | { kind: "jpeg"; peerId: string; tsUs: number; width: number; height: number; jpeg: Uint8Array }
  | { kind: "keyframe-requested" };

const textDecoder = new TextDecoder();

/** Parses one Rust → client message; null for malformed/unknown ones.
 *  `data`/`jpeg` are views into `buf` (no copy). `pcm` is a view when the
 *  payload happens to be 2-byte aligned, a copy otherwise. */
export function decodeServerMessage(buf: ArrayBuffer): ServerMessage | null {
  if (buf.byteLength < 1) return null;
  const view = new DataView(buf);
  const kind = view.getUint8(0);
  if (kind === MSG_KEYFRAME_REQUESTED) return { kind: "keyframe-requested" };
  if (kind !== MSG_AUDIO_OUT && kind !== MSG_H264_OUT && kind !== MSG_JPEG_OUT) return null;
  if (buf.byteLength < 2) return null;
  const peerLen = view.getUint8(1);
  const tsOffset = 2 + peerLen;
  const bodyOffset = tsOffset + 8;
  if (buf.byteLength < bodyOffset) return null;
  const peerId = textDecoder.decode(new Uint8Array(buf, 2, peerLen));
  const tsUs = readU64(view, tsOffset);

  if (kind === MSG_AUDIO_OUT) {
    const pcmBytes = buf.byteLength - bodyOffset;
    if (pcmBytes < 2) return null;
    const samples = pcmBytes >> 1;
    const pcm = bodyOffset % 2 === 0
      ? new Int16Array(buf, bodyOffset, samples)
      : new Int16Array(buf.slice(bodyOffset, bodyOffset + samples * 2));
    return { kind: "audio", peerId, tsUs, pcm };
  }
  if (kind === MSG_H264_OUT) {
    if (buf.byteLength < bodyOffset + 2) return null;
    const keyframe = (view.getUint8(bodyOffset) & 1) !== 0;
    return { kind: "h264", peerId, tsUs, keyframe, data: new Uint8Array(buf, bodyOffset + 1) };
  }
  if (buf.byteLength < bodyOffset + 5) return null;
  const width = view.getUint16(bodyOffset, true);
  const height = view.getUint16(bodyOffset + 2, true);
  return { kind: "jpeg", peerId, tsUs, width, height, jpeg: new Uint8Array(buf, bodyOffset + 4) };
}
