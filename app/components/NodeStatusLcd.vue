<script setup lang="ts">
import { truncateNodeId } from "~/utils/format";

// Home's single node readout: relay status, the node-ID fragment in dot
// matrix and three boot pips (node · relay · ready). Replaces the old
// identity card, connection progress line and relay badge.
const { nodeId, connectionProgress: step, nodeError } = useCall();
const { retryRelay } = useNodeRuntime();
const toast = useToast();

const STEPS = {
  "idle": { title: "Idle", led: "off", pips: 0 },
  "starting-node": { title: "Starting node", led: "primary", pips: 0 },
  "relay-connecting": { title: "Connecting to relay", led: "primary", pips: 1 },
  "node-ready": { title: "Relay online", led: "success", pips: 3 },
  "relay-degraded": { title: "Relay degraded", led: "warning", pips: 1 },
  "relay-offline": { title: "Relay offline", led: "error", pips: 1 },
  "connecting": { title: "Connecting", led: "primary", pips: 3 },
  "securing": { title: "Securing channel", led: "primary", pips: 3 },
  "connected": { title: "Connected", led: "success", pips: 3 },
} as const;

const current = computed(() => STEPS[step.value]);
const busy = computed(() => ["starting-node", "relay-connecting", "connecting", "securing"].includes(step.value));
const trouble = computed(() => step.value === "relay-degraded" || step.value === "relay-offline");

const nodeFragment = computed(() =>
  nodeId.value ? truncateNodeId(nodeId.value).replace("...", "…").toUpperCase() : "----…----");

const retrying = ref(false);
async function onRetry() {
  retrying.value = true;
  try {
    await retryRelay();
  } catch (e) {
    toast.add({ title: "Relay retry failed", description: String(e), color: "error" });
  } finally {
    retrying.value = false;
  }
}
</script>

<template>
  <div>
    <LcdReadout class="px-3.5 pt-3 pb-3">
      <div class="flex min-h-[24px] items-center gap-2" role="status" aria-live="polite">
        <StatusLed :color="current.led" :blink="busy || step === 'relay-degraded'" />
        <span class="text-[12px] font-bold uppercase tracking-[0.18em]">{{ current.title }}</span>
        <span class="flex-1" />
        <UButton
          v-if="trouble"
          size="xs"
          color="neutral"
          icon="i-lucide-refresh-cw"
          label="Retry"
          class="h-[26px]"
          :loading="retrying"
          @click="onRetry"
        />
      </div>

      <p class="my-3 overflow-hidden whitespace-nowrap" :aria-label="nodeId ? `Node ID ${nodeFragment}` : 'No node ID yet'">
        <span class="nf-dm text-[clamp(22px,8vw,31px)] md:text-[36px] md:[--nf-dm-pitch:3.2px]" :class="{ 'opacity-40': !nodeId }" aria-hidden="true">{{ nodeFragment }}</span>
      </p>

      <div class="flex items-center gap-2 text-[9px] font-bold tracking-[0.14em]">
        <span class="flex gap-[3px]" aria-hidden="true">
          <i
            v-for="i in 3"
            :key="i"
            class="h-[5px] w-3 rounded-[1px]"
            :class="[
              i <= current.pips ? 'bg-(--ui-color-primary-400)' : 'bg-(--nf-lcd-ghost)',
              busy && i === current.pips + 1 ? 'nf-blink bg-(--ui-color-primary-400)' : '',
            ]"
          />
        </span>
        <span class="text-lcd-dim">NODE · RELAY · READY</span>
        <span class="ms-auto">PERSISTENT</span>
      </div>
    </LcdReadout>
    <p v-if="nodeError" class="mt-3 text-[12px] text-error" role="alert">{{ nodeError }}</p>
  </div>
</template>
