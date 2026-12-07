<script setup lang="ts">
// LCD window: dark glass with violet ink. `bezel` frames it like a raised
// screen; without it the window is sunk flush into the panel. Pass `digits`
// for a seven-segment readout (timer, levels); anything else goes in the slot.
const { bezel = true, as = "div", digits, digitsLabel, digitsHeight = 22 } = defineProps<{
  bezel?: boolean;
  as?: string;
  digits?: string;
  /** Screen-reader text for the digits (defaults to the digits). */
  digitsLabel?: string;
  digitsHeight?: number;
}>();
</script>

<template>
  <component :is="as" class="nf-lcd" :class="{ 'nf-lcd--flat': !bezel }">
    <SegmentDigits v-if="digits !== undefined" :value="digits" :label="digitsLabel" :height="digitsHeight" />
    <slot />
  </component>
</template>
