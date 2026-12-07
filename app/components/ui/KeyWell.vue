<script setup lang="ts">
// Recessed well that groups keys: dock pills, row actions, segmented controls.
const { as = "div" } = defineProps<{ as?: string }>();
</script>

<template>
  <component :is="as" class="nf-well">
    <slot />
  </component>
</template>
