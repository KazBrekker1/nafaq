<script setup lang="ts">
// Q meter: four stepped bars in a small dark readout.
const { quality } = defineProps<{
  quality: "good" | "degraded" | "poor";
}>();

const config = computed(() => {
  switch (quality) {
    case "good": return { bars: 4, lit: "bg-(--ui-color-primary-400)" };
    case "degraded": return { bars: 2, lit: "bg-warning" };
    case "poor": return { bars: 1, lit: "bg-error" };
    default: return { bars: 1, lit: "bg-error" };
  }
});

const barHeights = [4, 7, 10, 13];
</script>

<template>
  <span
    class="inline-flex h-6 items-end gap-[2px] rounded-[2px] bg-black/85 py-[5px] ps-[6px] pe-[7px] shadow-[inset_0_0_0_1px_rgba(255,255,255,0.08)]"
    role="img"
    :aria-label="`Connection quality: ${quality}`"
  >
    <span class="me-[3px] self-center font-mono text-[9px] leading-none font-bold tracking-[0.1em] text-muted" aria-hidden="true">Q</span>
    <i
      v-for="(h, i) in barHeights"
      :key="i"
      class="w-[3px]"
      :class="i < config.bars ? config.lit : 'bg-[#363636]'"
      :style="{ height: `${h}px` }"
    />
  </span>
</template>
