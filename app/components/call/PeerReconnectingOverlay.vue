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
    <!-- The lining rebuilds from the crown while the dot blinks amber. -->
    <NafaqMark state="call-reconnecting" :size="32" decorative />
    <span class="font-mono text-[10px] font-bold uppercase tracking-[0.18em] text-warning">
      Reconnecting&hellip;
    </span>
  </div>

  <!-- Gave up: offer a way forward instead of a frozen tile. -->
  <div
    v-else-if="lost"
    class="absolute inset-0 z-20 flex flex-col items-center justify-center gap-3 bg-black/85 p-3 text-center"
    role="alert"
  >
    <!-- Fault code once, then a dark lining around a red dot. -->
    <NafaqMark state="error" :size="32" decorative />
    <span class="font-mono text-[10px] font-bold uppercase tracking-[0.18em] text-error">
      Connection lost
    </span>
    <span v-if="!canRetry" class="text-[12px] text-muted">Waiting for them to rejoin&hellip;</span>
    <div class="flex flex-wrap justify-center gap-2">
      <UButton v-if="canRetry" size="sm" color="neutral" icon="i-lucide-refresh-cw" label="Retry" @click="emit('retry')" />
      <UButton size="sm" color="error" variant="solid" icon="i-lucide-phone-off" label="Hang up" @click="emit('hangUp')" />
    </div>
  </div>
</template>
