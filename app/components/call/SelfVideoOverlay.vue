<script setup lang="ts">
defineProps<{
  audioMuted: boolean;
  videoMuted: boolean;
}>();
</script>

<template>
  <div class="absolute inset-0 pointer-events-none">
    <!-- Camera off overlay -->
    <div v-if="videoMuted" class="absolute inset-0 flex items-center justify-center bg-black/75">
      <UIcon name="i-lucide-video-off" class="size-6 text-dimmed" />
    </div>

    <!-- Mic off: a red key-cap -->
    <div
      v-if="audioMuted"
      class="absolute top-1 right-1 z-20 flex size-5 items-center justify-center rounded-[3px] bg-(--ui-color-error-500) sm:size-[22px]"
    >
      <UIcon name="i-lucide-mic-off" class="size-3 text-white" />
    </div>
  </div>
</template>
