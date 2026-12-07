<script setup lang="ts">
import type { LedColor } from "./StatusLed.vue";
import { avatarLetter } from "~/utils/format";

// Square monogram key-cap with an optional presence LED; `request` draws the
// dashed "?" used for people who aren't contacts yet.
const { name = "", size = "md", led, request = false } = defineProps<{
  name?: string;
  size?: "sm" | "md" | "lg" | "xl";
  /** Presence LED in the bottom-right corner; omit for none. */
  led?: LedColor;
  request?: boolean;
}>();

const SIZES = {
  sm: "size-[32px] text-[13px]",
  md: "size-[40px] text-[15px]",
  lg: "size-[52px] text-[20px]",
  xl: "size-[76px] text-[30px] rounded-[6px]",
} as const;
</script>

<template>
  <span class="nf-avatar" :class="[SIZES[size], { 'nf-avatar--request': request }]" aria-hidden="true">
    {{ request ? "?" : avatarLetter(name) }}
    <StatusLed
      v-if="led"
      :color="led"
      class="absolute -right-[3px] -bottom-[3px] outline-2 outline-(--ui-bg)"
    />
  </span>
</template>
