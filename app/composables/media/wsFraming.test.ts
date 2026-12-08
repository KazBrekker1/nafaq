import { describe, expect, it } from "vitest";
import {
  AUDIO_FRAME_SAMPLES,
  AUDIO_HEADER_BYTES,
  AUDIO_PACKET_BYTES,
  decodeServerMessage,
  encodeAudioFrame,
  encodeH264Frame,
  encodeReceiveMode,
  encodeRgbaFrame,
  H264_HEADER_BYTES,
  MSG_AUDIO_IN,
  MSG_H264_IN,
  MSG_RGBA_IN,
  readU64,
  writeAudioHeader,
  writeH264Header,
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

// pack_audio_mixed_out
function mixedFrame(mixTsUs: number, peers: Array<[string, number, number]>, pcm: Int16Array) {
  const ids = peers.map(([id]) => new TextEncoder().encode(id));
  const size = 10 + ids.reduce((n, id) => n + 1 + id.length + 9, 0) + pcm.length * 2;
  const out = new Uint8Array(size);
  const view = new DataView(out.buffer);
  out[0] = 0x16;
  writeU64(view, 1, mixTsUs);
  out[9] = peers.length;
  let at = 10;
  peers.forEach(([, rms, tsUs], i) => {
    out[at] = ids[i]!.length;
    out.set(ids[i]!, at + 1);
    at += 1 + ids[i]!.length;
    out[at] = rms;
    writeU64(view, at + 1, tsUs);
    at += 9;
  });
  pcm.forEach((sample, i) => view.setInt16(at + i * 2, sample, true));
  return out;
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

  it("0x02 tags the low simulcast layer with flags bit1", () => {
    const flags = (keyframe: boolean, layer?: "high" | "low") =>
      new Uint8Array(encodeH264Frame(1, keyframe, new Uint8Array([7]), layer))[9];
    expect([flags(false), flags(true), flags(false, "high"), flags(false, "low"), flags(true, "low")])
      .toEqual([0, 1, 0, 2, 3]);
    const packet = new Uint8Array(H264_HEADER_BYTES);
    writeH264Header(packet, 5, true, "low");
    expect(Array.from(packet)).toEqual([MSG_H264_IN, 5, 0, 0, 0, 0, 0, 0, 0, 3]);
  });

  it("0x03 RGBA: u16 dims, flags, then the timestamp", () => {
    const packet = new Uint8Array(encodeRgbaFrame(2, 1, true, 7, new Uint8Array(8).fill(9)));
    expect(Array.from(packet)).toEqual([
      MSG_RGBA_IN, 2, 0, 1, 0, 1, 7, 0, 0, 0, 0, 0, 0, 0, 9, 9, 9, 9, 9, 9, 9, 9,
    ]);
    const rgba = new Uint8Array(4);
    expect(new Uint8Array(encodeRgbaFrame(1, 1, false, 0, rgba, "low"))[5]).toBe(2);
    expect(new Uint8Array(encodeRgbaFrame(1, 1, true, 0, rgba, "low"))[5]).toBe(3);
    expect(new Uint8Array(encodeRgbaFrame(1, 1, false, 0, rgba, "high"))[5]).toBe(0);
  });

  it("0x04 receive mode", () => {
    expect(Array.from(encodeReceiveMode(true))).toEqual([0x04, 1]);
    expect(Array.from(encodeReceiveMode(false))).toEqual([0x04, 0]);
  });
});

describe("Rust → client framing", () => {
  it("0x16 mixed audio: peer levels and timestamps, then the mix (even and odd offsets)", () => {
    const pcm = Int16Array.from({ length: AUDIO_FRAME_SAMPLES }, (_, i) => i * 37 - 16_000);
    for (const peers of [
      [["alice", 200, 40_000], ["bob", 3, 0xdead_beef]],
      [["abc", 15, 2 ** 40 + 7]],
    ] as Array<Array<[string, number, number]>>) {
      const msg = decodeServerMessage(mixedFrame(0x0102_0304_0506, peers, pcm).buffer);
      expect(msg).toMatchObject({
        kind: "audio-mixed",
        mixTsUs: 0x0102_0304_0506,
        peers: peers.map(([peerId, rms, tsUs]) => ({ peerId, rms, tsUs })),
      });
      expect(Array.from((msg as { pcm: Int16Array }).pcm)).toEqual(Array.from(pcm));
    }
  });

  it("0x16 with no peers is still a valid frame", () => {
    const msg = decodeServerMessage(mixedFrame(9, [], new Int16Array([5, -5])).buffer);
    expect(msg).toMatchObject({ kind: "audio-mixed", mixTsUs: 9, peers: [] });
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

  it("0x15 layer demand flags", () => {
    const demand = (flags: number) => decodeServerMessage(new Uint8Array([0x15, flags]).buffer);
    expect(demand(0x0f)).toEqual({ kind: "layer-demand", needHigh: true, needLow: true, highKeyframe: true, lowKeyframe: true });
    expect(demand(0b0101)).toEqual({ kind: "layer-demand", needHigh: true, needLow: false, highKeyframe: true, lowKeyframe: false });
    expect(demand(0x0a)).toEqual({ kind: "layer-demand", needHigh: false, needLow: true, highKeyframe: false, lowKeyframe: true });
    expect(demand(0)).toEqual({ kind: "layer-demand", needHigh: false, needLow: false, highKeyframe: false, lowKeyframe: false });
  });

  it("rejects malformed or unknown messages", () => {
    expect(decodeServerMessage(new ArrayBuffer(0))).toBeNull();
    expect(decodeServerMessage(new Uint8Array([0x7f, 1, 2]).buffer)).toBeNull();
    expect(decodeServerMessage(new Uint8Array([0x11, 1, 0]).buffer)).toBeNull(); // retired per-peer audio
    expect(decodeServerMessage(new Uint8Array([0x14, 0x01]).buffer)).toBeNull(); // retired keyframe request
    expect(decodeServerMessage(new Uint8Array([0x12, 10, 1, 2]).buffer)).toBeNull(); // truncated peer/ts
    expect(decodeServerMessage(peerHeader(0x13, "p", 1, 2).out.buffer)).toBeNull(); // short jpeg header
    expect(decodeServerMessage(new Uint8Array([0x15]).buffer)).toBeNull(); // no flags
    const mixed = mixedFrame(1, [["alice", 20, 2]], new Int16Array(4));
    expect(decodeServerMessage(mixed.slice(0, 20).buffer)).toBeNull(); // truncated peer entry
    expect(decodeServerMessage(mixed.slice(0, mixed.length - 8).buffer)).toBeNull(); // no samples
  });
});
