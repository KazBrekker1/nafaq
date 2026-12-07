<script setup lang="ts">
// The static Nafaq mark ("Tube", seven lining cells): NafaqMark at rest.
// Use NafaqMark directly where the mark carries a state.
const { size = 20 } = defineProps<{ size?: number }>();
</script>

<template>
  <NafaqMark state="idle" :size="size" decorative />
</template>
