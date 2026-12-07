<script setup lang="ts">
import type { MediaDevice } from "~/composables/useMedia";

// The parent's class (e.g. responsive `hidden sm:flex`) lands on the chevron
// key and is merged with its own classes.
defineOptions({ inheritAttrs: false });

defineProps<{
  label: string;
  devices: MediaDevice[];
  selectedId: string;
}>();

const emit = defineEmits<{
  select: [deviceId: string];
}>();

// Narrow chevron key attached to its toggle inside the dock well; it stays
// pressed while the picker is open (data-state=open, from the key theme).
const TRIGGER = "h-[42px] w-[24px] sm:h-[48px] sm:w-[26px] p-0 justify-center rounded-[6px] text-toned";
</script>

<template>
  <UPopover :content="{ side: 'top', sideOffset: 10 }" :ui="{ content: 'dark min-w-[15rem] max-w-[20rem]' }">
    <template #default="{ open }">
      <UButton
        v-bind="$attrs"
        icon="i-lucide-chevron-up"
        color="neutral"
        :class="TRIGGER"
        :ui="{ leadingIcon: ['size-[16px] transition-transform duration-150', open ? 'rotate-180' : ''] }"
        :aria-label="`Select ${label.toLowerCase()}`"
      />
    </template>

    <template #content="{ close }">
      <div class="p-[6px]">
        <div class="flex items-center gap-2 px-[10px] pt-[8px] pb-[10px]">
          <span class="nf-num" aria-hidden="true">01</span>
          <span class="label text-[9px]">{{ label }}</span>
        </div>
        <button
          v-for="device in devices"
          :key="device.deviceId"
          type="button"
          class="flex min-h-[40px] w-full items-center gap-[10px] rounded-[4px] px-[10px] py-[8px] text-left text-[13.5px] transition-colors focus-visible:outline-2 focus-visible:outline-primary"
          :class="device.deviceId === selectedId ? 'bg-well text-highlighted shadow-(--nf-recess)' : 'text-muted hover:bg-white/5 hover:text-default'"
          :aria-current="device.deviceId === selectedId ? 'true' : undefined"
          @click="emit('select', device.deviceId); close?.()"
        >
          <StatusLed :color="device.deviceId === selectedId ? 'primary' : 'off'" />
          <span class="truncate">{{ device.label }}</span>
        </button>
        <div v-if="devices.length === 0" class="px-[10px] py-[10px] text-sm text-muted">
          No devices found
        </div>
      </div>
    </template>
  </UPopover>
</template>
