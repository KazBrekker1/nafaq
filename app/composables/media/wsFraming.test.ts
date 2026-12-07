import { describe, expect, it } from "vitest";
import {
  AUDIO_HEADER_BYTES,
  AUDIO_PACKET_BYTES,
  decodeServerMessage,
  encodeAudioFrame,
  encodeH264Frame,
  encodeReceiveMode,
  encodeRgbaFrame,
  MSG_AUDIO_IN,
  MSG_H264_IN,
  MSG_RGBA_IN,
  readU64,
  writeAudioHeader,
  writeU64,
} from "./wsFraming";

// Server-side packers, mirroring src-tauri/src/media_ws.rs (pack_*_out).
function peerHeader(kind: number, peer: string, tsUs: number, extra: number) {
  const id = new TextEncoder().encode(peer);
  const out = new Uint8Array(2 + id.length + 8 + extra);
  out[0] = kind;
  out[1] = id.length;
  out.set(id, 2);
  writeU64(new DataView(out.buffer), 2 + id.length, tsUs);
  return { out, body: 2 + id.length + 8 };
}

describe("client → Rust framing", () => {
  it("0x01 audio: type, u64 LE µs timestamp, i16 LE samples", () => {
    const ts = 2 ** 40 + 1234; // needs more than 32 bits
    const packet = new Uint8Array(encodeAudioFrame(ts, new Int16Array([1, -2, 32767, -32768])));
    expect(packet[0]).toBe(MSG_AUDIO_IN);
    const view = new DataView(packet.buffer);
    expect(readU64(view, 1)).toBe(ts);
    expect(view.getUint32(1, true)).toBe(1234);
    expect(view.getUint32(5, true)).toBe(256);
    expect([1, -2, 32767, -32768].map((_, i) => view.getInt16(9 + i * 2, true))).toEqual([1, -2, 32767, -32768]);
  });

  it("writeAudioHeader fills the header of a worklet-built packet", () => {
    const packet = new ArrayBuffer(AUDIO_PACKET_BYTES);
    new DataView(packet).setInt16(AUDIO_HEADER_BYTES, -5, true);
    writeAudioHeader(packet, 999);
    const view = new DataView(packet);
    expect(view.getUint8(0)).toBe(MSG_AUDIO_IN);
    expect(readU64(view, 1)).toBe(999);
    expect(view.getInt16(AUDIO_HEADER_BYTES, true)).toBe(-5);
    expect(AUDIO_PACKET_BYTES).toBe(9 + 1920);
  });

  it("0x02 encoded H.264: timestamp, keyframe flag, Annex-B payload", () => {
    const packet = new Uint8Array(encodeH264Frame(99, true, new Uint8Array([0, 0, 1, 0x65])));
    expect(Array.from(packet)).toEqual([MSG_H264_IN, 99, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 0x65]);
    expect(new Uint8Array(encodeH264Frame(1, false, new Uint8Array([7])))[9]).toBe(0);
  });

  it("0x03 RGBA: u16 dims, flags, then the timestamp", () => {
    const packet = new Uint8Array(encodeRgbaFrame(2, 1, true, 7, new Uint8Array(8).fill(9)));
    expect(Array.from(packet)).toEqual([
      MSG_RGBA_IN, 2, 0, 1, 0, 1, 7, 0, 0, 0, 0, 0, 0, 0, 9, 9, 9, 9, 9, 9, 9, 9,
    ]);
  });

  it("0x04 receive mode", () => {
    expect(Array.from(encodeReceiveMode(true))).toEqual([0x04, 1]);
    expect(Array.from(encodeReceiveMode(false))).toEqual([0x04, 0]);
  });
});

describe("Rust → client framing", () => {
  it("0x11 decoded audio (even and odd payload offsets)", () => {
    for (const peer of ["peer", "abc"]) {
      const { out, body } = peerHeader(0x11, peer, 5_000_000, 4);
      new DataView(out.buffer).setInt16(body, 1, true);
      new DataView(out.buffer).setInt16(body + 2, -300, true);
      const msg = decodeServerMessage(out.buffer);
      expect(msg).toMatchObject({ kind: "audio", peerId: peer, tsUs: 5_000_000 });
      expect(Array.from((msg as { pcm: Int16Array }).pcm)).toEqual([1, -300]);
    }
  });

  it("0x12 raw H.264 with keyframe flag", () => {
    const { out, body } = peerHeader(0x12, "ab", 0x0102, 3);
    out[body] = 1;
    out.set([7, 8], body + 1);
    const msg = decodeServerMessage(out.buffer);
    expect(msg).toMatchObject({ kind: "h264", peerId: "ab", tsUs: 0x0102, keyframe: true });
    expect(Array.from((msg as { data: Uint8Array }).data)).toEqual([7, 8]);
  });

  it("0x13 JPEG with u16 dimensions", () => {
    const { out, body } = peerHeader(0x13, "ab", 3, 6);
    const view = new DataView(out.buffer);
    view.setUint16(body, 640, true);
    view.setUint16(body + 2, 360, true);
    out.set([0xff, 0xd8], body + 4);
    const msg = decodeServerMessage(out.buffer);
    expect(msg).toMatchObject({ kind: "jpeg", peerId: "ab", tsUs: 3, width: 640, height: 360 });
    expect(Array.from((msg as { jpeg: Uint8Array }).jpeg)).toEqual([0xff, 0xd8]);
  });

  it("0x14 keyframe request", () => {
    expect(decodeServerMessage(new Uint8Array([0x14, 0x01]).buffer)).toEqual({ kind: "keyframe-requested" });
  });

  it("rejects malformed or unknown messages", () => {
    expect(decodeServerMessage(new ArrayBuffer(0))).toBeNull();
    expect(decodeServerMessage(new Uint8Array([0x7f, 1, 2]).buffer)).toBeNull();
    expect(decodeServerMessage(new Uint8Array([0x11, 10, 1, 2]).buffer)).toBeNull(); // truncated peer/ts
    expect(decodeServerMessage(peerHeader(0x11, "p", 1, 0).out.buffer)).toBeNull(); // no samples
    expect(decodeServerMessage(peerHeader(0x13, "p", 1, 2).out.buffer)).toBeNull(); // short jpeg header
  });
});
