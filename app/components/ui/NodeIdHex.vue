<script setup lang="ts">
// A full node ID as grouped hex in a flush LCD. The first and last groups are
// lit: they are what people compare.
const { nodeId } = defineProps<{ nodeId?: string | null }>();

const groups = computed(() => nodeId?.match(/.{1,4}/g) ?? []);
</script>

<template>
  <LcdReadout :bezel="false" class="px-3 py-2.5 text-[12px] leading-[1.65] font-bold tracking-[0.08em] break-words select-text [word-spacing:0.25em]">
    <template v-if="groups.length">
      <span
        v-for="(group, i) in groups"
        :key="i"
        :class="i === 0 || i === groups.length - 1 ? '' : 'text-lcd-dim'"
      >{{ group }}{{ i < groups.length - 1 ? " " : "" }}</span>
    </template>
    <span v-else class="text-lcd-dim">—</span>
  </LcdReadout>
</template>
