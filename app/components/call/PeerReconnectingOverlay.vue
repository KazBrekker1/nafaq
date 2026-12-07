<script setup lang="ts">
import type { PeerConnectionStatus } from "~/composables/useNodeRuntime";

const { status = undefined, canRetry = false } = defineProps<{
  /** The peer's call connection status (useNodeRuntime). */
  status?: PeerConnectionStatus;
  /** Whether we can re-dial (we joined via a ticket). */
  canRetry?: boolean;
}>();
const emit = defineEmits<{ retry: []; hangUp: [] }>();

const lost = computed(() => status === "failed" || status === "disconnected");
</script>

<template>
  <!-- Sustained reconnect: an unmistakable, non-interactive overlay. -->
  <div
    v-if="status === 'reconnecting'"
    class="absolute inset-0 z-20 flex flex-col items-center justify-center gap-3 bg-black/80 pointer-events-none"
  >
    <div class="reconnect-spinner" aria-hidden="true" />
    <span class="text-[10px] font-black uppercase tracking-[3px] text-warning">Reconnecting&hellip;</span>
  </div>

  <!-- Gave up: offer a way forward instead of a frozen tile. -->
  <div
    v-else-if="lost"
    class="absolute inset-0 z-20 flex flex-col items-center justify-center gap-3 bg-black/85 p-3 text-center"
    role="alert"
  >
    <UIcon name="i-heroicons-signal-slash" class="text-xl text-error" />
    <span class="text-[10px] font-black uppercase tracking-[3px] text-error">Connection lost</span>
    <span v-if="!canRetry" class="text-[10px] text-dimmed">Waiting for them to rejoin&hellip;</span>
    <div class="flex flex-wrap justify-center gap-2">
      <UButton v-if="canRetry" size="xs" icon="i-heroicons-arrow-path" label="Retry" @click="emit('retry')" />
      <UButton size="xs" color="error" variant="subtle" icon="i-heroicons-phone-x-mark" label="Hang up" @click="emit('hangUp')" />
    </div>
  </div>
</template>

<style scoped>
.reconnect-spinner {
  width: 22px;
  height: 22px;
  border: 3px solid var(--ui-warning);
  border-right-color: transparent;
  border-bottom-color: transparent;
  animation: call-reconnect-spin 0.9s linear infinite;
}

@keyframes call-reconnect-spin {
  to { transform: rotate(360deg); }
}
</style>
