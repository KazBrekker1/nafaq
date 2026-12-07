import { LinearResampler, NETWORK_SAMPLE_RATE } from "~/utils/jitterBuffer";
import { AUDIO_FRAME_SAMPLES, AUDIO_HEADER_BYTES } from "./wsFraming";

// Mic capture AudioWorklet: resamples to 48 kHz when the OS forces another
// rate, accumulates 960-sample (20 ms) frames, converts to Int16 LE and
// computes the frame RMS — all on the audio thread. Each frame is posted as a
// ready-to-send 0x01 packet (PCM already at offset AUDIO_HEADER_BYTES; the
// main thread only stamps type + timestamp), transferring the buffer.
// 50 messages/s instead of one per 128-sample quantum (375/s).

export const CAPTURE_PROCESSOR_NAME = "nafaq-capture";

/** Message posted by the capture worklet once per 20 ms frame. */
export interface CaptureFrameMessage {
  /** AUDIO_PACKET_BYTES long; bytes [0, AUDIO_HEADER_BYTES) left for the header. */
  packet: ArrayBuffer;
  rms: number;
}

export function captureWorkletSource() {
  return `
const LinearResampler = (${LinearResampler.toString()});
const FRAME = ${AUDIO_FRAME_SAMPLES};
const HEADER = ${AUDIO_HEADER_BYTES};
const NETWORK_RATE = ${NETWORK_SAMPLE_RATE};
class NafaqCaptureProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this.resampler = sampleRate !== NETWORK_RATE ? new LinearResampler(sampleRate, NETWORK_RATE) : null;
    this.frame = new Float32Array(FRAME);
    this.fill = 0;
  }
  process(inputs) {
    const ch = inputs[0] && inputs[0][0];
    if (!ch || ch.length === 0) return true;
    const samples = this.resampler ? this.resampler.process(ch) : ch;
    let offset = 0;
    while (offset < samples.length) {
      const n = Math.min(FRAME - this.fill, samples.length - offset);
      this.frame.set(samples.subarray(offset, offset + n), this.fill);
      this.fill += n;
      offset += n;
      if (this.fill === FRAME) {
        this.fill = 0;
        this.flush();
      }
    }
    return true;
  }
  flush() {
    const packet = new ArrayBuffer(HEADER + FRAME * 2);
    const view = new DataView(packet);
    let sum = 0;
    for (let i = 0; i < FRAME; i++) {
      const s = this.frame[i];
      sum += s * s;
      view.setInt16(HEADER + i * 2, Math.max(-32768, Math.min(32767, Math.round(s * 32767))), true);
    }
    this.port.postMessage({ packet, rms: Math.sqrt(sum / FRAME) }, [packet]);
  }
}
registerProcessor(${JSON.stringify(CAPTURE_PROCESSOR_NAME)}, NafaqCaptureProcessor);
`;
}
