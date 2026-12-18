<script setup lang="ts">
export type ConnectionTransport = "direct" | "relay" | "none";

const {
  transport,
  rttMs = null,
  variant = "pill",
} = defineProps<{
  transport: ConnectionTransport;
  rttMs?: number | null;
  /** `"pill"` for call top bar (matches CallConnectionQuality), `"inline"` for DM header & peer tiles. */
  variant?: "pill" | "inline";
}>();

const isDirect = computed(() => transport === "direct");
const label = computed(() => (isDirect.value ? "UDP" : "RELAY"));
const rttLabel = computed(() => (typeof rttMs === "number" && Number.isFinite(rttMs) && rttMs > 0 ? `${Math.round(rttMs)}ms` : ""));
const tooltip = computed(() =>
  isDirect.value
    ? `Direct P2P UDP connection (hole-punched)${rttLabel.value ? ` · ${rttLabel.value}` : ""}`
    : `End-to-end encrypted via relay${rttLabel.value ? ` · ${rttLabel.value}` : ""}`,
);
</script>

<template>
  <span
    v-if="transport !== 'none'"
    :title="tooltip"
    :aria-label="tooltip"
    :class="variant === 'pill'
      ? 'inline-flex h-6 items-center gap-1.5 rounded-[2px] bg-black/85 px-2 font-mono text-[9px] leading-none font-bold tracking-[0.12em] shadow-[inset_0_0_0_1px_rgba(255,255,255,0.08)]'
      : 'inline-flex items-center gap-1 rounded-[2px] px-1.5 py-[2px] font-mono text-[9px] leading-none font-bold tracking-[0.12em] bg-white/[0.04] shadow-[inset_0_0_0_1px_rgba(255,255,255,0.08)]'"
  >
    <StatusLed :color="isDirect ? 'success' : 'warning'" size="sm" />
    <span :class="isDirect ? 'text-success' : 'text-warning'">{{ label }}</span>
    <span v-if="rttLabel" class="text-muted">{{ rttLabel }}</span>
  </span>
</template>
