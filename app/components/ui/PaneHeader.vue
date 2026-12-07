<script setup lang="ts">
// Desktop pane header (md+): "03 MESSAGES" on the left, keys on the right.
// Phones use the app header instead, so this renders nothing below md.
// Sticky so it stays put when a single-column page scrolls under it.
const { index, label = "", as = "h1" } = defineProps<{
  index?: string;
  label?: string;
  /** Heading element: h1 for the page's own pane, h2 for a side column. */
  as?: string;
}>();
</script>

<template>
  <div class="sticky top-0 z-10 hidden h-[56px] shrink-0 items-center justify-between gap-3 border-b border-seam bg-panel px-4 md:flex">
    <div class="flex min-w-0 items-center gap-2">
      <slot name="title">
        <span v-if="index" class="nf-num" aria-hidden="true">{{ index }}</span>
        <component :is="as" class="label truncate text-highlighted">{{ label }}</component>
      </slot>
    </div>
    <div v-if="$slots.actions" class="flex shrink-0 items-center gap-2">
      <slot name="actions" />
    </div>
  </div>
</template>
