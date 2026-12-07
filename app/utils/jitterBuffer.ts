// Playback jitter buffer for one remote peer's decoded audio.
//
// Runs inside an AudioWorklet: packets are pushed as they arrive and the
// audio thread pulls exactly what it needs every render quantum, so playback
// is paced by the output clock rather than by packet arrival times.
// - Start (and restart after an underrun) waits until `target` is buffered.
// - An underrun raises the target; long stretches without one lower it.
// - Too much buffered (burst after a stall, or sender clock running fast)
//   drops the oldest audio back down to the target, so latency can't creep.
//
// Written without class fields or outside references: the worklet source is
// built from `PcmJitterBuffer.toString()` (see playbackWorkletSource).

export class PcmJitterBuffer {
  sampleRate: number;
  capacity: number;
  ring: Float32Array;
  readPos: number;
  size: number;
  target: number;
  minTarget: number;
  maxTarget: number;
  maxExcess: number;
  targetStep: number;
  relaxAfter: number;
  fadeLen: number;
  fadeRemaining: number;
  playing: boolean;
  stableSamples: number;
  underruns: number;
  droppedSamples: number;

  constructor(sampleRate: number) {
    const ms = (value: number) => Math.round((sampleRate * value) / 1000);
    this.sampleRate = sampleRate;
    this.capacity = ms(2000);
    this.ring = new Float32Array(this.capacity);
    this.readPos = 0;
    this.size = 0;
    this.minTarget = ms(40);
    this.maxTarget = ms(240);
    this.target = ms(60);
    this.maxExcess = ms(100);
    this.targetStep = ms(20);
    this.relaxAfter = sampleRate * 10;
    this.fadeLen = ms(5);
    this.fadeRemaining = 0;
    this.playing = false;
    this.stableSamples = 0;
    this.underruns = 0;
    this.droppedSamples = 0;
  }

  push(samples: Float32Array) {
    let input = samples;
    if (input.length > this.capacity) input = input.subarray(input.length - this.capacity);
    const overflow = this.size + input.length - this.capacity;
    if (overflow > 0) this.skip(overflow);
    let writePos = (this.readPos + this.size) % this.capacity;
    const first = Math.min(input.length, this.capacity - writePos);
    this.ring.set(input.subarray(0, first), writePos);
    if (first < input.length) this.ring.set(input.subarray(first), 0);
    this.size += input.length;
  }

  pull(out: Float32Array) {
    if (!this.playing) {
      if (this.size < this.target) {
        out.fill(0);
        return;
      }
      this.playing = true;
      this.fadeRemaining = this.fadeLen;
    }

    if (this.size > this.target + this.maxExcess) {
      this.skip(this.size - this.target);
      this.fadeRemaining = this.fadeLen;
    }

    const n = Math.min(out.length, this.size);
    for (let i = 0; i < n; i++) {
      let sample = this.ring[this.readPos]!;
      if (this.fadeRemaining > 0) {
        sample *= 1 - this.fadeRemaining / this.fadeLen;
        this.fadeRemaining--;
      }
      out[i] = sample;
      this.readPos = (this.readPos + 1) % this.capacity;
    }
    this.size -= n;

    if (n < out.length) {
      out.fill(0, n);
      this.playing = false;
      this.underruns++;
      this.stableSamples = 0;
      this.target = Math.min(this.maxTarget, this.target + this.targetStep);
      return;
    }

    this.stableSamples += out.length;
    if (this.stableSamples >= this.relaxAfter) {
      this.stableSamples = 0;
      this.target = Math.max(this.minTarget, this.target - Math.round(this.targetStep / 2));
    }
  }

  skip(count: number) {
    const n = Math.min(count, this.size);
    this.readPos = (this.readPos + n) % this.capacity;
    this.size -= n;
    this.droppedSamples += n;
  }
}

// Streaming linear-interpolation resampler (mono). Keeps the last input
// sample and the fractional read position across blocks, so consecutive
// blocks join without clicks or drift. Used inside the capture worklet
// (device rate -> 48 kHz) and the playback worklet (48 kHz -> device rate)
// when the OS forces a different AudioContext rate. Like PcmJitterBuffer it
// is self-contained: worklet sources embed `LinearResampler.toString()`.
export class LinearResampler {
  inRate: number;
  outRate: number;
  step: number;
  /** Position of the next output sample in input coordinates; -1 = `last`. */
  pos: number;
  last: number;
  primed: boolean;

  constructor(inRate: number, outRate: number) {
    this.inRate = inRate;
    this.outRate = outRate;
    this.step = inRate / outRate;
    this.pos = 0;
    this.last = 0;
    this.primed = false;
  }

  process(input: Float32Array): Float32Array {
    const n = input.length;
    if (n === 0) return new Float32Array(0);
    if (this.inRate === this.outRate) return input.slice();
    if (!this.primed) {
      this.primed = true;
      this.last = input[0]!;
      this.pos = 0;
    }
    const capacity = Math.max(0, Math.ceil((n - 1 - this.pos) / this.step) + 1);
    const out = new Float32Array(capacity);
    let count = 0;
    let pos = this.pos;
    while (pos <= n - 1 && count < capacity) {
      const i0 = Math.floor(pos);
      const frac = pos - i0;
      const s0 = i0 < 0 ? this.last : input[i0]!;
      const s1 = i0 + 1 <= n - 1 ? input[i0 + 1]! : s0;
      out[count++] = s0 + (s1 - s0) * frac;
      pos += this.step;
    }
    this.pos = pos - n;
    this.last = input[n - 1]!;
    return count === capacity ? out : out.subarray(0, count);
  }
}

export const PLAYBACK_PROCESSOR_NAME = "nafaq-playback";
/** Rate of the decoded PCM the backend sends (Opus decoder output). */
export const NETWORK_SAMPLE_RATE = 48_000;
/** Quanta between playout reports to the main thread (~43 ms at 48 kHz). */
export const PLAYOUT_REPORT_QUANTA = 16;

/** Playout position a playback worklet reports for A/V sync. */
export interface PlayoutReport {
  /** Whether the jitter buffer is currently playing (not refilling). */
  playing: boolean;
  /** Sender timestamp (µs) of the next sample to be rendered. */
  playoutUs: number;
  /** AudioContext.currentTime when the report was taken. */
  at: number;
}

/** Source for the playback AudioWorklet module (one processor per peer).
 *  Messages in: `{ pcm: Float32Array (48 kHz), tsUs?: number }`. Messages
 *  out: PlayoutReport every PLAYOUT_REPORT_QUANTA render quanta. */
export function playbackWorkletSource() {
  return `
const PcmJitterBuffer = (${PcmJitterBuffer.toString()});
const LinearResampler = (${LinearResampler.toString()});
const NETWORK_RATE = ${NETWORK_SAMPLE_RATE};
const REPORT_QUANTA = ${PLAYOUT_REPORT_QUANTA};
class NafaqPlaybackProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this.buffer = new PcmJitterBuffer(sampleRate);
    this.resampler = sampleRate !== NETWORK_RATE ? new LinearResampler(NETWORK_RATE, sampleRate) : null;
    this.endTsUs = -1;
    this.quanta = 0;
    this.port.onmessage = (event) => {
      const data = event.data;
      if (!data || !data.pcm) return;
      const pcm = this.resampler ? this.resampler.process(data.pcm) : data.pcm;
      this.buffer.push(pcm);
      if (typeof data.tsUs === "number") {
        this.endTsUs = data.tsUs + (data.pcm.length / NETWORK_RATE) * 1e6;
      }
    };
  }
  process(_inputs, outputs) {
    const out = outputs[0] && outputs[0][0];
    if (out) this.buffer.pull(out);
    if (++this.quanta >= REPORT_QUANTA) {
      this.quanta = 0;
      if (this.endTsUs >= 0) {
        this.port.postMessage({
          playing: this.buffer.playing,
          playoutUs: this.endTsUs - (this.buffer.size / sampleRate) * 1e6,
          at: typeof currentTime === "number" ? currentTime : 0,
        });
      }
    }
    return true;
  }
}
registerProcessor(${JSON.stringify(PLAYBACK_PROCESSOR_NAME)}, NafaqPlaybackProcessor);
`;
}
