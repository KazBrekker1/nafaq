<script setup lang="ts">
import { linkifyText, openExternalUrl } from "~/utils/linkify";

const { text, inverted = false } = defineProps<{
  text: string;
  inverted?: boolean;
}>();

const segments = computed(() => linkifyText(text));
</script>

<template>
  <span>
    <template v-for="(seg, idx) in segments" :key="idx">
      <a
        v-if="seg.type === 'link'"
        :href="seg.value"
        class="underline decoration-current/60 underline-offset-2 hover:decoration-current break-all"
        :class="inverted ? 'text-inverted' : 'text-primary'"
        rel="noopener noreferrer"
        @click.prevent="openExternalUrl(seg.value)"
      >{{ seg.value }}</a>
      <template v-else>{{ seg.value }}</template>
    </template>
  </span>
</template>
