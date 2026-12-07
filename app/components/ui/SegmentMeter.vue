<script setup lang="ts">
// Segmented bar: transfer progress (24 steps) or a level meter (20 steps with
// a peak cell). `value` is 0..1; null shows an indeterminate, blinking bar.
const { value, segments = 24, peak = false, height = 8, label } = defineProps<{
  value: number | null;
  segments?: number;
  /** Light the last lit cell brighter, like a level meter's peak. */
  peak?: boolean;
  height?: number;
  /** When set, the meter is announced as a progress bar with this name. */
  label?: string;
}>();

const lit = computed(() => (value === null ? 0 : Math.round(Math.min(1, Math.max(0, value)) * segments)));
const percent = computed(() => (value === null ? undefined : Math.round(Math.min(1, Math.max(0, value)) * 100)));

function cellClass(i: number): string {
  if (value === null) return i % 3 === 0 ? "bg-(--ui-color-primary-400) nf-blink" : "bg-[#1f1f1f]";
  if (i >= lit.value) return "bg-[#1f1f1f]";
  if (peak && i === lit.value - 1) return "bg-(--ui-color-primary-200)";
  return "bg-(--ui-color-primary-400)";
}
</script>

<template>
  <div
    class="grid gap-[2px]"
    :style="{ gridTemplateColumns: `repeat(${segments}, minmax(0, 1fr))`, height: `${height}px` }"
    :role="label ? 'progressbar' : undefined"
    :aria-label="label"
    :aria-valuemin="label ? 0 : undefined"
    :aria-valuemax="label ? 100 : undefined"
    :aria-valuenow="label ? percent : undefined"
    :aria-hidden="label ? undefined : 'true'"
  >
    <i v-for="i in segments" :key="i" class="rounded-[1px]" :class="cellClass(i - 1)" />
  </div>
</template>
