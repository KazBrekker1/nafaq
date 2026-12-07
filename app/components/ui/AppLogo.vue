<script setup lang="ts">
// The Nafaq mark: a violet key-cap with a tunnel arch (نفق = tunnel).
const { size = 20 } = defineProps<{ size?: number }>();
</script>

<template>
  <svg :width="size" :height="size" viewBox="0 0 20 20" aria-hidden="true" class="shrink-0">
    <rect width="20" height="20" rx="3" fill="var(--ui-color-primary-400)" />
    <path d="M4.5 16.5V10a5.5 5.5 0 0 1 11 0v6.5h-3.2V10a2.3 2.3 0 0 0-4.6 0v6.5z" fill="#171717" />
  </svg>
</template>
