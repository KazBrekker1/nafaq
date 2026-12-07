<script setup lang="ts">
// The Nafaq mark, "Tube": a tunnel seen head-on (نفق = tunnel). The bowl is
// the floor of ن (nūn), three lining segments close the bore, and the dot is
// the light at the end. Source: src-tauri/icons/source/nafaq-mark.svg.
const { size = 20 } = defineProps<{ size?: number }>();
</script>

<template>
  <svg :width="size" :height="size" viewBox="0 0 24 24" aria-hidden="true" class="shrink-0">
    <path
      fill="var(--ui-color-primary-400)"
      d="M2 12A10 10 0 0 0 22 12H18.5A6.5 6.5 0 0 1 5.5 12ZM2.021 11.355A10 10 0 0 1 6.452 3.68L7.284 4.928A8.5 8.5 0 0 0 3.518 11.451ZM7.569 3.035A10 10 0 0 1 16.431 3.035L15.766 4.38A8.5 8.5 0 0 0 8.234 4.38ZM17.548 3.68A10 10 0 0 1 21.979 11.355L20.482 11.451A8.5 8.5 0 0 0 16.716 4.928Z"
    />
    <path fill="var(--ui-text-highlighted)" d="M12 9.5L14.5 12L12 14.5L9.5 12Z" />
  </svg>
</template>
