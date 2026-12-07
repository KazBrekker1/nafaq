import { describe, expect, it } from "vitest";
import { LinearResampler, PcmJitterBuffer, PLAYBACK_PROCESSOR_NAME, playbackWorkletSource } from "./jitterBuffer";

const RATE = 48_000;
const QUANTUM = 128;
const FRAME = 960; // 20 ms

function frame(value: number, length = FRAME) {
  return new Float32Array(length).fill(value);
}

function pull(buffer: PcmJitterBuffer, length = QUANTUM) {
  const out = new Float32Array(length);
  buffer.pull(out);
  return out;
}

describe("PcmJitterBuffer", () => {
  it("stays silent until the target is buffered, then plays in order", () => {
    const buffer = new PcmJitterBuffer(RATE);
    buffer.push(frame(0.1));
    expect(pull(buffer).every((s) => s === 0)).toBe(true);

    buffer.push(frame(0.2));
    buffer.push(frame(0.3)); // 60 ms buffered = initial target
    const out = pull(buffer, FRAME * 3);
    expect(out[FRAME - 1]).toBeCloseTo(0.1);
    expect(out[FRAME + 10]).toBeCloseTo(0.2);
    expect(out[FRAME * 3 - 1]).toBeCloseTo(0.3);
  });

  it("fades in on start to avoid a click", () => {
    const buffer = new PcmJitterBuffer(RATE);
    for (let i = 0; i < 3; i++) buffer.push(frame(1));
    const out = pull(buffer);
    expect(out[0]).toBeLessThan(0.1);
    expect(out[QUANTUM - 1]).toBeGreaterThan(0.4);
  });

  it("raises the target after an underrun and re-buffers before resuming", () => {
    const buffer = new PcmJitterBuffer(RATE);
    for (let i = 0; i < 3; i++) buffer.push(frame(0.5));
    const initialTarget = buffer.target;
    pull(buffer, FRAME * 3 + 10); // runs dry
    expect(buffer.underruns).toBe(1);
    expect(buffer.target).toBeGreaterThan(initialTarget);

    buffer.push(frame(0.5)); // below the new target: still silent
    expect(pull(buffer).every((s) => s === 0)).toBe(true);
  });

  it("drops the oldest audio when a burst exceeds the latency budget", () => {
    const buffer = new PcmJitterBuffer(RATE);
    for (let i = 0; i < 20; i++) buffer.push(frame(i / 100)); // 400 ms burst
    pull(buffer);
    // Latency is pulled back to about the target, not 400 ms.
    expect(buffer.size).toBeLessThanOrEqual(buffer.target);
    expect(buffer.droppedSamples).toBeGreaterThan(0);
    // What survives is the newest audio.
    expect(pull(buffer, buffer.size).at(-1)).toBeCloseTo(0.19);
  });

  it("relaxes the target after a long stable stretch", () => {
    const buffer = new PcmJitterBuffer(RATE);
    buffer.target = buffer.maxTarget;
    const start = buffer.target;
    for (let i = 0; i < 520; i++) {
      buffer.push(frame(0.1));
      pull(buffer, FRAME);
    }
    expect(buffer.target).toBeLessThan(start);
  });

  it("wraps around the ring without corrupting order", () => {
    const buffer = new PcmJitterBuffer(RATE);
    for (let i = 0; i < 400; i++) {
      buffer.push(frame((i % 7) / 10));
      pull(buffer, FRAME);
    }
    buffer.push(frame(0.9));
    const out = pull(buffer, buffer.size);
    expect(out.at(-1)).toBeCloseTo(0.9);
  });
});

describe("LinearResampler", () => {
  function sine(rate: number, freq: number, start: number, length: number) {
    const out = new Float32Array(length);
    for (let i = 0; i < length; i++) out[i] = Math.sin((2 * Math.PI * freq * (start + i)) / rate);
    return out;
  }

  it("passes equal rates through unchanged (as a copy)", () => {
    const input = frame(0.3, 128);
    const out = new LinearResampler(48_000, 48_000).process(input);
    expect(out).toEqual(input);
    expect(out).not.toBe(input);
  });

  it("produces the right number of samples over many blocks (44.1 kHz -> 48 kHz)", () => {
    const resampler = new LinearResampler(44_100, 48_000);
    let produced = 0;
    for (let i = 0; i < 441; i++) produced += resampler.process(frame(0.1, 100)).length; // 1 s of input
    expect(Math.abs(produced - 48_000)).toBeLessThanOrEqual(2);
  });

  it("downsamples too (48 kHz -> 44.1 kHz)", () => {
    const resampler = new LinearResampler(48_000, 44_100);
    let produced = 0;
    for (let i = 0; i < 375; i++) produced += resampler.process(frame(0.1, 128)).length; // 1 s
    expect(Math.abs(produced - 44_100)).toBeLessThanOrEqual(2);
  });

  it("joins blocks seamlessly (a resampled sine stays a clean sine)", () => {
    const inRate = 44_100;
    const outRate = 48_000;
    const freq = 440;
    const resampler = new LinearResampler(inRate, outRate);
    const chunks: Float32Array[] = [];
    let offset = 0;
    for (const size of [128, 37, 128, 1, 300, 128]) {
      chunks.push(resampler.process(sine(inRate, freq, offset, size)));
      offset += size;
    }
    const out = new Float32Array(chunks.reduce((n, c) => n + c.length, 0));
    let at = 0;
    for (const c of chunks) {
      out.set(c, at);
      at += c.length;
    }
    const expected = sine(outRate, freq, 0, out.length);
    let maxError = 0;
    for (let i = 0; i < out.length; i++) maxError = Math.max(maxError, Math.abs(out[i]! - expected[i]!));
    // Linear interpolation error for a 440 Hz tone at 44.1 kHz is ~1%.
    expect(maxError).toBeLessThan(0.02);
  });
});

function loadWorklet(rate: number) {
  let registered: any = null;
  const posted: any[] = [];
  class FakeProcessor {
    port = {
      onmessage: null as ((event: { data: unknown }) => void) | null,
      postMessage: (message: unknown) => posted.push(message),
    };
  }
  const run = new Function(
    "AudioWorkletProcessor",
    "registerProcessor",
    "sampleRate",
    "currentTime",
    playbackWorkletSource(),
  );
  run(FakeProcessor, (name: string, ctor: unknown) => {
    registered = { name, ctor };
  }, rate, 1.5);
  return { registered, processor: new registered.ctor(), posted };
}

describe("playbackWorkletSource", () => {
  it("registers a processor that pulls from the jitter buffer", () => {
    const { registered, processor } = loadWorklet(RATE);
    expect(registered.name).toBe(PLAYBACK_PROCESSOR_NAME);
    for (let i = 0; i < 3; i++) processor.port.onmessage({ data: { pcm: frame(0.25) } });
    const out = new Float32Array(QUANTUM);
    expect(processor.process([], [[out]])).toBe(true);
    processor.process([], [[out]]); // past the 5 ms fade-in
    expect(out[QUANTUM - 1]).toBeCloseTo(0.25);
  });

  it("resamples 48 kHz network audio when the context runs at 44.1 kHz", () => {
    const { processor } = loadWorklet(44_100);
    for (let i = 0; i < 4; i++) processor.port.onmessage({ data: { pcm: frame(0.5) } });
    // 4 × 20 ms at 44.1 kHz.
    expect(Math.abs(processor.buffer.size - 4 * 882)).toBeLessThanOrEqual(2);
    expect(processor.buffer.sampleRate).toBe(44_100);
  });

  it("reports the sender timestamp being played for A/V sync", () => {
    const { processor, posted } = loadWorklet(RATE);
    for (let i = 0; i < 3; i++) {
      processor.port.onmessage({ data: { pcm: frame(0.1), tsUs: 1_000_000 + i * 20_000 } });
    }
    const out = new Float32Array(QUANTUM);
    for (let i = 0; i < 16; i++) processor.process([], [[out]]);
    expect(posted).toHaveLength(1);
    const report = posted[0];
    expect(report.playing).toBe(true);
    expect(report.at).toBe(1.5);
    // Newest audio ends at 1.06 s; what's still buffered hasn't played yet.
    const bufferedUs = (processor.buffer.size / RATE) * 1e6;
    expect(report.playoutUs).toBeCloseTo(1_060_000 - bufferedUs, 0);
    expect(report.playoutUs).toBeCloseTo(1_000_000 + (16 * QUANTUM / RATE) * 1e6, -2);
  });
});
