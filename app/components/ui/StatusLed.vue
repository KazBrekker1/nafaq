<script setup lang="ts">
// A status LED. Colour is never the only signal: pair it with text, or give
// it a label so screen readers announce the state.
export type LedColor = "off" | "primary" | "success" | "warning" | "error" | "hollow";

const { color = "off", blink = false, size = "md", label } = defineProps<{
  color?: LedColor;
  blink?: boolean;
  size?: "sm" | "md";
  label?: string;
}>();
</script>

<template>
  <span
    class="nf-led"
    :class="[{ 'nf-blink': blink }, size === 'sm' ? 'size-[5px]' : '']"
    :data-color="color"
    :role="label ? 'img' : undefined"
    :aria-label="label"
    :aria-hidden="label ? undefined : 'true'"
  />
</template>
