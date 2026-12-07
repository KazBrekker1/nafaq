<script setup lang="ts">
import type { MediaDevice } from "~/composables/useMedia";

// The parent's class (e.g. responsive `hidden sm:flex`) lands on the chevron
// trigger and is merged with its own classes.
defineOptions({ inheritAttrs: false });

defineProps<{
  label: string;
  devices: MediaDevice[];
  selectedId: string;
}>();

const emit = defineEmits<{
  select: [deviceId: string];
}>();

// Chevron segment of the call-dock split pill: ghost variant (no brutalist
// hard shadow), rounded on the outer end only, full dock height.
const TRIGGER = [
  "shrink-0 justify-center p-0 h-[44px] sm:h-[48px] w-[38px] rounded-e-full rounded-s-none pe-[4px]",
  "bg-transparent text-toned hover:bg-white/10 hover:text-highlighted",
  "shadow-none hover:shadow-none active:shadow-none hover:translate-x-0 hover:translate-y-0 active:translate-x-0 active:translate-y-0",
  "transition-colors duration-150",
  "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary",
].join(" ");

const CONTENT = "dark min-w-[15rem] max-w-[20rem] rounded-[14px] bg-neutral-900/95 ring-white/10 backdrop-blur-xl shadow-[0_16px_48px_-12px_rgba(0,0,0,0.85)]";
</script>

<template>
  <UPopover :content="{ side: 'top', sideOffset: 10 }" :ui="{ content: CONTENT }">
    <template #default="{ open }">
      <UButton
        v-bind="$attrs"
        icon="i-lucide-chevron-up"
        color="neutral"
        variant="ghost"
        size="md"
        :class="[TRIGGER, open && 'bg-white/10 text-highlighted']"
        :ui="{ leadingIcon: ['size-[16px] transition-transform duration-150', open ? 'rotate-180' : ''] }"
        :aria-label="`Select ${label.toLowerCase()}`"
      />
    </template>

    <template #content="{ close }">
      <div class="p-[6px]">
        <div class="px-[10px] pt-[6px] pb-[8px] text-[10px] font-semibold uppercase tracking-[0.18em] text-dimmed">
          {{ label }}
        </div>
        <button
          v-for="device in devices"
          :key="device.deviceId"
          type="button"
          class="flex min-h-[40px] w-full items-center gap-[10px] rounded-[8px] px-[10px] py-[8px] text-left text-sm transition-colors hover:bg-white/10 focus-visible:outline-2 focus-visible:outline-primary"
          :class="device.deviceId === selectedId ? 'text-highlighted' : 'text-muted hover:text-default'"
          :aria-current="device.deviceId === selectedId ? 'true' : undefined"
          @click="emit('select', device.deviceId); close?.()"
        >
          <span class="flex size-[16px] shrink-0 items-center justify-center">
            <UIcon v-if="device.deviceId === selectedId" name="i-lucide-check" class="size-[16px] text-primary" />
          </span>
          <span class="truncate">{{ device.label }}</span>
        </button>
        <div v-if="devices.length === 0" class="px-[10px] py-[10px] text-sm text-muted">
          No devices found
        </div>
      </div>
    </template>
  </UPopover>
</template>
