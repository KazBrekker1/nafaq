<script setup lang="ts">
import { DEFAULT_RELAY_ID } from "~/composables/useRelayConfig";
import { relayHost, truncateNodeId } from "~/utils/format";
import type { NafaqMarkState } from "~/utils/nafaqMark";

// Home's single node readout: relay status, the node-ID fragment in dot
// matrix and three boot pips (node · relay · ready). Replaces the old
// identity card, connection progress line and relay badge.
const { nodeId, connectionProgress: step, nodeError } = useCall();
const { retryRelay, relayUrl, isCustomRelay, relayRttMs } = useNodeRuntime();
const { switchRelay } = useRelayConfig();
const toast = useToast();

// The mark stands in for the status LED (motion study G1); the title next
// to it is the live region, so the mark itself is decorative.
const STEPS = {
  "idle": { title: "Idle", mark: "idle", pips: 0 },
  "starting-node": { title: "Starting node", mark: "boot", pips: 0 },
  "relay-connecting": { title: "Connecting to relay", mark: "relay-connecting", pips: 1 },
  "node-ready": { title: "Relay online", mark: "relay-online", pips: 3 },
  "relay-degraded": { title: "Relay degraded", mark: "relay-degraded", pips: 1 },
  "relay-offline": { title: "Relay offline", mark: "relay-offline", pips: 1 },
  "connecting": { title: "Connecting", mark: "call-connecting", pips: 3 },
  "securing": { title: "Securing channel", mark: "call-connecting", pips: 3 },
  "connected": { title: "Connected", mark: "call-active", pips: 3 },
} as const satisfies Record<string, { title: string; mark: NafaqMarkState; pips: number }>;

const current = computed(() => {
  const s = STEPS[step.value];
  return step.value === "node-ready" && isCustomRelay.value ? { ...s, title: "Own relay · online" } : s;
});
const host = computed(() => relayHost(relayUrl.value));
const busy = computed(() => ["starting-node", "relay-connecting", "connecting", "securing"].includes(step.value));
const trouble = computed(() => step.value === "relay-degraded" || step.value === "relay-offline");
// A custom relay that's down gets a one-tap way back to the Nafaq relay.
const recovery = computed(() => trouble.value && isCustomRelay.value);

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

const fallingBack = ref(false);
async function useDefaultRelay() {
  fallingBack.value = true;
  try {
    await switchRelay(DEFAULT_RELAY_ID);
    toast.add({ title: "Switched to the Nafaq relay", description: "Your relay stays saved in Settings.", color: "success" });
  } catch (e) {
    toast.add({ title: "Couldn't switch relay", description: String(e), color: "error" });
  } finally {
    fallingBack.value = false;
  }
}
</script>

<template>
  <div>
    <LcdReadout class="px-3.5 pt-3 pb-3">
      <div class="flex min-h-[28px] items-center gap-2.5" role="status" aria-live="polite">
        <NafaqMark :state="current.mark" :size="28" decorative instant-on-mount />
        <span class="text-[12px] font-bold uppercase tracking-[0.18em]">{{ current.title }}</span>
        <span class="flex-1" />
        <UButton
          v-if="trouble && !recovery"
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
        <span class="ms-auto truncate">{{ host }}</span>
        <span v-if="step === 'node-ready' && relayRttMs != null" class="shrink-0">{{ relayRttMs }} MS</span>
      </div>
    </LcdReadout>
    <div v-if="recovery" class="mt-3 rounded-[5px] border border-warning/50 bg-warning/5 p-3" role="alert">
      <p class="label text-warning">Relay {{ step === "relay-degraded" ? "degraded" : "offline" }}</p>
      <p class="mt-1 text-[12px] text-muted">{{ host }} isn't answering. Switching to the Nafaq relay keeps your saved relay for later.</p>
      <div class="mt-2.5 flex gap-2">
        <UButton size="sm" color="neutral" icon="i-lucide-refresh-cw" label="Retry" :loading="retrying" @click="onRetry" />
        <UButton size="sm" variant="solid" label="Use Nafaq relay" :loading="fallingBack" @click="useDefaultRelay" />
      </div>
    </div>
    <p v-if="nodeError" class="mt-3 text-[12px] text-error" role="alert">{{ nodeError }}</p>
  </div>
</template>
