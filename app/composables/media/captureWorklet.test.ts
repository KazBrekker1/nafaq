import { describe, expect, it } from "vitest";
import { CAPTURE_PROCESSOR_NAME, captureWorkletSource } from "./captureWorklet";
import { AUDIO_FRAME_SAMPLES, AUDIO_HEADER_BYTES, AUDIO_PACKET_BYTES } from "./wsFraming";

function loadCaptureWorklet(rate: number) {
  let registered: any = null;
  const posted: { message: any; transfer: unknown[] }[] = [];
  class FakeProcessor {
    port = {
      postMessage: (message: unknown, transfer: unknown[] = []) => posted.push({ message, transfer }),
    };
  }
  new Function("AudioWorkletProcessor", "registerProcessor", "sampleRate", captureWorkletSource())(
    FakeProcessor,
    (name: string, ctor: unknown) => { registered = { name, ctor }; },
    rate,
  );
  return { name: registered.name, processor: new registered.ctor(), posted };
}

function feed(processor: any, quanta: number, value: number) {
  for (let i = 0; i < quanta; i++) processor.process([[new Float32Array(128).fill(value)]]);
}

describe("capture worklet", () => {
  it("posts one ready-to-send 20 ms Int16 packet per 960 samples, transferring it", () => {
    const { name, processor, posted } = loadCaptureWorklet(48_000);
    expect(name).toBe(CAPTURE_PROCESSOR_NAME);
    feed(processor, 7, 0.5); // 896 samples: not a full frame yet
    expect(posted).toHaveLength(0);
    feed(processor, 1, 0.5); // 1024
    expect(posted).toHaveLength(1);
    const { message, transfer } = posted[0]!;
    expect(message.packet.byteLength).toBe(AUDIO_PACKET_BYTES);
    expect(transfer).toEqual([message.packet]);
    const view = new DataView(message.packet);
    expect(view.getInt16(AUDIO_HEADER_BYTES, true)).toBe(Math.round(0.5 * 32767));
    expect(view.getInt16(AUDIO_HEADER_BYTES + (AUDIO_FRAME_SAMPLES - 1) * 2, true)).toBe(Math.round(0.5 * 32767));
    expect(message.rms).toBeCloseTo(0.5);
    // 50 packets per second of input.
    feed(processor, 375 - 8, 0.5);
    expect(posted).toHaveLength(50);
  });

  it("clamps out-of-range samples", () => {
    const { processor, posted } = loadCaptureWorklet(48_000);
    feed(processor, 8, 2);
    const view = new DataView(posted[0]!.message.packet);
    expect(view.getInt16(AUDIO_HEADER_BYTES, true)).toBe(32767);
  });

  it("resamples a 44.1 kHz device to 48 kHz frames", () => {
    const { processor, posted } = loadCaptureWorklet(44_100);
    // One second of 44.1 kHz input (≈344.5 quanta) → ~50 frames of 960.
    feed(processor, 345, 0.25);
    expect(posted.length).toBeGreaterThanOrEqual(49);
    expect(posted.length).toBeLessThanOrEqual(50);
    expect(posted[0]!.message.rms).toBeCloseTo(0.25);
  });
});
