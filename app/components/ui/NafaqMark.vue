<script setup lang="ts">
import { computed, nextTick, onMounted, ref, useTemplateRef, watch } from "vue";
import { useDocumentVisibility, useIntersectionObserver, usePreferredReducedMotion } from "@vueuse/core";
import {
  MARK_BOWL, MARK_BOWL_MID, MARK_DOT, MARK_PACKET, MARK_SEGMENTS,
  isClockDriven, isOneShot, markLabel, quantise, resolveCompact, usesPacket, usesRibs, valueFrame,
  type NafaqMarkDetail, type NafaqMarkState,
} from "~/utils/nafaqMark";

// The Nafaq mark, "Tube", in motion: a tunnel seen head-on (نفق = tunnel).
// The bowl is your node and the floor of ن, the seven lining cells are the
// network (the crown cell is the relay), the dot is the peer or the goal and
// doubles as the mark's LED (amber degraded/reconnecting, red error).
// Time-based states are CSS keyframes (assets/css/nafaq-mark.css), held
// frames only; transfer / update / call-speaking follow a quantised `value`.
// docs/design/nafaq-logo-motion.html, section H, is the spec.
const {
  state = "idle",
  value = 0,
  size = 20,
  detail = "auto",
  label,
  decorative = false,
  instantOnMount = false,
} = defineProps<{
  state?: NafaqMarkState;
  /** 0..1 · transfer and update: progress; call-speaking: level. */
  value?: number | null;
  /** px */
  size?: number;
  /** auto: compact (no ribs or packet, simpler scores) below 40px. */
  detail?: NafaqMarkDetail;
  /** Overrides the per-state accessible name. */
  label?: string;
  /** aria-hidden: use when the text next to the mark already says the same. */
  decorative?: boolean;
  /**
   * Mounted already in a one-shot state (relay-online on a page revisit, a
   * delivered file in history): show its last frame without playing it.
   * Later changes into a one-shot play as usual. `boot` always plays.
   */
  instantOnMount?: boolean;
}>();

const emit = defineEmits<{
  /** A one-shot state (boot, relay-online, verifying, success, call-ended, error) finished. */
  settled: [state: NafaqMarkState];
}>();

const svg = useTemplateRef<SVGSVGElement>("svg");

const compact = computed(() => resolveCompact(detail, size));
// Quantised: the template reads `step`, never the raw value, so a value
// that moves within a step patches nothing.
const step = computed(() => quantise(state, value));
const frame = computed(() => valueFrame(state, step.value, compact.value));
const ariaLabel = computed(() => (decorative ? undefined : (label ?? markLabel(state, step.value))));
const ribs = computed(() => !compact.value && usesRibs(state));
const packet = computed(() => !compact.value && usesPacket(state));

// ── One-shots ─────────────────────────────────────────────
const reducedMotion = usePreferredReducedMotion();
const skipIntro = ref(instantOnMount && isOneShot(state) && state !== "boot");
const finished = ref(skipIntro.value);

function finish(forState: NafaqMarkState) {
  if (finished.value || forState !== state || !isOneShot(forState)) return;
  finished.value = true;
  emit("settled", forState);
}

// Reduced motion shows the static frame at once: nothing to wait for.
function settleIfStatic() {
  if (!finished.value && isOneShot(state) && reducedMotion.value === "reduce") {
    const s = state;
    void nextTick(() => finish(s));
  }
}

watch(() => state, () => {
  skipIntro.value = false;
  finished.value = false;
  settleIfStatic();
});
onMounted(settleIfStatic);

// Every part of a one-shot shares one duration, so the first end is the end.
// (A state change mid-play cancels instead, which fires no animationend.)
function onAnimationEnd(event: AnimationEvent) {
  if (event.animationName.startsWith("nm-")) finish(state);
}

// ── Pausing ───────────────────────────────────────────────
// Only marks with something on a clock are observed; idle and settled marks
// cost nothing.
const animating = computed(() => isClockDriven(state, step.value) && !(isOneShot(state) && finished.value));
const onScreen = ref(true);
useIntersectionObserver(
  computed(() => (animating.value ? svg.value : null)),
  (entries) => {
    const entry = entries[entries.length - 1];
    if (entry) onScreen.value = entry.isIntersecting;
  },
  { rootMargin: "120px" },
);
const visibility = useDocumentVisibility();
const paused = computed(() => animating.value && (!onScreen.value || visibility.value === "hidden"));

// ── Inline frames for value states ────────────────────────
const bowlStyle = computed(() => (frame.value ? { opacity: frame.value.bowl } : undefined));
const fillStyle = computed(() => {
  const fill = frame.value?.fill;
  return fill ? { opacity: 1, strokeDasharray: fill.dasharray, strokeDashoffset: fill.offset } : undefined;
});
const dotStyle = computed(() => {
  const f = frame.value;
  if (!f) return undefined;
  return f.dotScale === 1 ? { opacity: f.dot } : { opacity: f.dot, transform: `scale(${f.dotScale})` };
});
function segStyle(i: number) {
  const f = frame.value;
  return f ? { opacity: f.segs[i] } : undefined;
}
</script>

<template>
  <svg
    ref="svg"
    class="nm"
    :width="size"
    :height="size"
    :style="{ width: `${size}px`, height: `${size}px` }"
    viewBox="0 0 24 24"
    focusable="false"
    :data-state="state"
    :data-detail="compact ? 'compact' : 'full'"
    :data-paused="paused ? '' : undefined"
    :data-settled="skipIntro ? '' : undefined"
    :role="decorative ? undefined : 'img'"
    :aria-label="ariaLabel"
    :aria-hidden="decorative ? 'true' : undefined"
    @animationend="onAnimationEnd"
  >
    <!-- Paint order: ribs, bowl, fill, cells, packet, dot. -->
    <template v-if="ribs">
      <g class="nm-rib nm-r1"><path v-for="d in MARK_SEGMENTS" :key="d" :d="d" /></g>
      <g class="nm-rib nm-r2"><path v-for="d in MARK_SEGMENTS" :key="d" :d="d" /></g>
    </template>
    <path class="nm-bowl" :d="MARK_BOWL" :style="bowlStyle" />
    <path class="nm-fill" :d="MARK_BOWL_MID" pathLength="100" :style="fillStyle" />
    <path
      v-for="(d, i) in MARK_SEGMENTS"
      :key="i"
      class="nm-seg"
      :class="[`nm-s${i + 1}`, { 'nm-active': frame?.active === i }]"
      :d="d"
      :style="segStyle(i)"
    />
    <path v-if="packet" class="nm-packet" :d="MARK_PACKET" />
    <path class="nm-dot" :d="MARK_DOT" :style="dotStyle" />
  </svg>
</template>
