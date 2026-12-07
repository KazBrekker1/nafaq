// The Nafaq "Tube" mark: geometry, state metadata and the value-driven
// frames. NafaqMark.vue renders it; the time-based states are CSS keyframes
// in assets/css/nafaq-mark.css. Both come from the motion study
// (docs/design/nafaq-logo-motion.html), with the lining at N = 7.

import type { RelayStatus } from "~/composables/useNodeRuntime";

export type NafaqMarkState =
  | "idle"
  | "boot" | "loading" | "empty" | "update"
  | "relay-connecting" | "relay-online" | "relay-degraded" | "relay-offline"
  | "call-outgoing" | "call-incoming" | "call-connecting"
  | "call-active" | "call-speaking" | "call-muted"
  | "call-reconnecting" | "call-ended"
  | "path-direct" | "path-relayed"
  | "verifying" | "transfer" | "success" | "error";

export type NafaqMarkDetail = "auto" | "full" | "compact";

/** Lining cells. The keyframes CSS is generated for this N. */
export const MARK_N = 7;
/** The crown cell (index), centred over the dot: "the relay". */
export const MARK_CROWN = (MARK_N - 1) >> 1;

// 24-unit grid. Ring centre 12,12, outer r 10, inner r 8.5; parallel-sided
// 1.2-unit slots between the cells and above the bowl (lining(7, 1.2)).
export const MARK_BOWL = "M2 12A10 10 0 0 0 22 12H18.5A6.5 6.5 0 0 1 5.5 12Z";
// The bowl's centreline: stroked 3.5 wide it covers the bowl exactly, so
// progress is a plain stroke-dashoffset (pathLength 100).
export const MARK_BOWL_MID = "M3.75 12A8.25 8.25 0 0 0 20.25 12";
export const MARK_DOT = "M12 9.5L14.5 12L12 14.5L9.5 12Z";
export const MARK_PACKET = "M12 10.9L13.1 12L12 13.1L10.9 12Z";
export const MARK_SEGMENTS: readonly string[] = [
  "M2.072 10.8A10 10 0 0 1 2.933 7.783L4.255 8.497A8.5 8.5 0 0 0 3.585 10.8Z",
  "M3.503 6.727A10 10 0 0 1 5.517 4.386L6.421 5.587A8.5 8.5 0 0 0 4.826 7.442Z",
  "M6.476 3.664A10 10 0 0 1 9.283 2.376L9.604 3.845A8.5 8.5 0 0 0 7.38 4.865Z",
  "M10.456 2.12A10 10 0 0 1 13.544 2.12L13.223 3.589A8.5 8.5 0 0 0 10.777 3.589Z",
  "M14.717 2.376A10 10 0 0 1 17.524 3.664L16.62 4.865A8.5 8.5 0 0 0 14.396 3.845Z",
  "M18.483 4.386A10 10 0 0 1 20.497 6.727L19.174 7.442A8.5 8.5 0 0 0 17.579 5.587Z",
  "M21.067 7.783A10 10 0 0 1 21.928 10.8L20.415 10.8A8.5 8.5 0 0 0 19.745 8.497Z",
];

/** Below this size `detail="auto"` drops ribs and packets (compact score). */
export const MARK_COMPACT_BELOW = 40;

/** Opacity levels: lit 100, half 45, ghost 16 (an unlit LCD segment). */
export const LIT = 1;
export const HALF = 0.45;
export const GHOST = 0.16;

export const MARK_LABELS: Record<NafaqMarkState, string> = {
  "idle": "Nafaq",
  "boot": "Starting",
  "loading": "Loading",
  "empty": "Nafaq",
  "update": "Downloading update",
  "relay-connecting": "Relay connecting",
  "relay-online": "Relay online",
  "relay-degraded": "Relay degraded",
  "relay-offline": "Offline",
  "call-outgoing": "Calling",
  "call-incoming": "Incoming call",
  "call-connecting": "Connecting call",
  "call-active": "In call",
  "call-speaking": "Speaking",
  "call-muted": "Microphone muted",
  "call-reconnecting": "Reconnecting",
  "call-ended": "Call ended",
  "path-direct": "Direct connection",
  "path-relayed": "Relayed connection",
  "verifying": "Verifying key",
  "transfer": "Transferring",
  "success": "Done",
  "error": "Failed",
};

/** Play once, hold the last frame and emit `settled`. */
const ONE_SHOT = new Set<NafaqMarkState>(["boot", "relay-online", "verifying", "success", "call-ended", "error"]);
/** Driven by `value` (quantised), not by a clock. */
const VALUE = new Set<NafaqMarkState>(["transfer", "update", "call-speaking"]);
/** Static frames: nothing runs. */
const STATIC = new Set<NafaqMarkState>(["idle", "call-muted"]);
/** Use the rib copies of the lining (full detail only). */
const RIBS = new Set<NafaqMarkState>(["call-outgoing", "call-incoming"]);
/** Use the packet (full detail only). */
const PACKET = new Set<NafaqMarkState>(["path-direct", "path-relayed"]);

export const isOneShot = (state: NafaqMarkState) => ONE_SHOT.has(state);
export const isValueState = (state: NafaqMarkState) => VALUE.has(state);
export const usesRibs = (state: NafaqMarkState) => RIBS.has(state);
export const usesPacket = (state: NafaqMarkState) => PACKET.has(state);

/**
 * Whether anything runs on a clock in this state at this step: loops, the
 * transfer cursor, and one-shots until they settle. idle, call-muted, update
 * and call-speaking only change when their inputs do.
 */
export function isClockDriven(state: NafaqMarkState, step: number): boolean {
  if (STATIC.has(state)) return false;
  if (state === "transfer") return step < MARK_N;
  return !VALUE.has(state);
}

export function resolveCompact(detail: NafaqMarkDetail, size: number): boolean {
  return detail === "compact" || (detail === "auto" && size < MARK_COMPACT_BELOW);
}

const clamp01 = (v: number | null | undefined) => Math.max(0, Math.min(1, Number.isFinite(v) ? (v as number) : 0));

/** Bowl fill resolution for `update`: the 24-step progress-bar grid. */
export const UPDATE_STEPS = 24;
/** Speaking meter rungs: 0 … crown + 1 (lit pairs from both horns). */
export const SPEAK_LEVELS = MARK_CROWN + 1;

/**
 * The quantised value for a value-driven state, so the DOM only changes on a
 * step change:
 * - transfer: lit cells 0 … N-1, or N when complete (v ≥ 1)
 * - update: bowl steps 0 … 23, or 24 when complete
 * - call-speaking: meter level 0 … crown + 1
 * Other states: 0.
 */
export function quantise(state: NafaqMarkState, value: number | null | undefined): number {
  const v = clamp01(value);
  switch (state) {
    case "transfer": return v >= 1 ? MARK_N : Math.floor(v * MARK_N + 1e-9);
    case "update": return v >= 1 ? UPDATE_STEPS : Math.floor(v * UPDATE_STEPS + 1e-9);
    case "call-speaking": return Math.round(v * SPEAK_LEVELS);
    default: return 0;
  }
}

/** Percentage of the quantised step, for value labels. */
function stepPercent(state: NafaqMarkState, step: number): number | null {
  if (state === "transfer") return Math.round((step / MARK_N) * 100);
  if (state === "update") return Math.round((step / UPDATE_STEPS) * 100);
  return null;
}

/** The accessible name: the per-state label, plus the percentage for progress. */
export function markLabel(state: NafaqMarkState, step = 0): string {
  const pct = stepPercent(state, step);
  return pct === null ? MARK_LABELS[state] : `${MARK_LABELS[state]}, ${pct}%`;
}

export interface MarkFrame {
  bowl: number;
  /** Bowl fill stroke: dasharray + dashoffset (pathLength 100), or none. */
  fill: { dasharray: string; offset: number } | null;
  segs: number[];
  /** The blinking transfer cursor (CSS keyframe), or -1. */
  active: number;
  dot: number;
  dotScale: number;
}

const full = (): MarkFrame => ({ bowl: LIT, fill: null, segs: Array(MARK_N).fill(LIT), active: -1, dot: LIT, dotScale: 1 });
const fromHorn = (i: number) => Math.min(i, MARK_N - 1 - i);

/**
 * The frame a value-driven state shows for a quantised step (the study's
 * xfer / upd / speak). The cursor cell carries the half level, which is
 * what reduced motion shows; with motion its keyframe blinks it.
 */
export function valueFrame(state: NafaqMarkState, step: number, compact: boolean): MarkFrame | null {
  switch (state) {
    case "transfer": {
      if (step >= MARK_N) return full();
      const segs = Array.from({ length: MARK_N }, (_, i) => (i < step ? LIT : i === step ? HALF : GHOST));
      return { ...full(), segs, active: step, dot: GHOST };
    }
    case "update": {
      if (step >= UPDATE_STEPS) return full();
      const offset = +(100 - (step / UPDATE_STEPS) * 100).toFixed(3);
      return { ...full(), bowl: GHOST, fill: { dasharray: "100 100", offset }, segs: Array(MARK_N).fill(GHOST), dot: GHOST };
    }
    case "call-speaking": {
      const segs = Array.from({ length: MARK_N }, (_, i) => (fromHorn(i) < step ? LIT : 0.4));
      return { ...full(), segs, dotScale: compact ? 1 : 1 + 0.12 * Math.min(step, 3) };
    }
    default:
      return null;
  }
}

/** The relay readouts (Home LCD, rail, phone header, Settings). */
export function relayMarkState(status: RelayStatus, hasNode: boolean): NafaqMarkState {
  switch (status) {
    case "offline": return "relay-offline";
    case "degraded": return "relay-degraded";
    case "online": return hasNode ? "relay-online" : "boot";
    default: return hasNode ? "relay-connecting" : "boot";
  }
}
