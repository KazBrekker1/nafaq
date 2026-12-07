<script setup lang="ts">
// Mini LCD count: "03", "99+".
const { value, max = 99, label } = defineProps<{
  value: number;
  max?: number;
  /** Screen-reader text, e.g. "3 unread". Defaults to the number. */
  label?: string;
}>();

const text = computed(() => (value > max ? `${max}+` : String(Math.max(0, value)).padStart(2, "0")));
</script>

<template>
  <span class="nf-count">
    <span aria-hidden="true">{{ text }}</span>
    <span class="sr-only">{{ label ?? value }}</span>
  </span>
</template>
