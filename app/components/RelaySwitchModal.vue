<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { useRelayConfig, type RelayPreset } from "~/composables/useRelayConfig";
import { relayHost } from "~/utils/format";

// Confirms a live relay hot-swap: what changes, who hears about it, and
// whether a call blocks it.
const open = defineModel<boolean>("open", { required: true });
const { preset } = defineProps<{ preset: RelayPreset | null }>();

const { config, refresh, switchRelay } = useRelayConfig();
const toast = useToast();
const switching = ref(false);

watch(open, (isOpen) => {
  if (isOpen) void refresh().catch(() => {});
});

const fromHost = computed(() => relayHost(config.value?.activeUrl));
const toHost = computed(() => relayHost(preset?.url));
const online = computed(() => config.value?.onlineContacts ?? []);
const onlineNames = computed(() => online.value.slice(0, 3).map(c => c.displayName).join(", ")
  + (online.value.length > 3 ? ` +${online.value.length - 3}` : ""));
const offlineCount = computed(() => config.value?.offlineContactCount ?? 0);
const inCall = computed(() => config.value?.inCall === true);

function plural(n: number, word: string) {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

async function confirm() {
  if (!preset || switching.value) return;
  switching.value = true;
  try {
    await switchRelay(preset.id);
    toast.add({ title: `Switched to ${preset.name}`, description: toHost.value, color: "success" });
    open.value = false;
  } catch (e) {
    toast.add({ title: "Couldn't switch relay", description: String(e), color: "error" });
  } finally {
    switching.value = false;
  }
}
</script>

<template>
  <UModal
    v-model:open="open"
    title="Switch relay"
    description="Live handoff, no restart."
    :ui="{ content: 'md:max-w-[460px]' }"
  >
    <template #body>
      <div class="space-y-3.5">
        <LcdReadout :bezel="false" class="flex items-center gap-2 px-3 py-2.5 text-[11px] font-bold tracking-[0.08em]">
          <span class="truncate text-lcd-dim">{{ fromHost }}</span>
          <span aria-label="to">→</span>
          <span class="truncate">{{ toHost }}</span>
        </LcdReadout>

        <ol class="space-y-2.5 text-[13px] text-muted">
          <li class="flex gap-2.5">
            <span class="nf-num mt-px">01</span>
            <span><b class="text-default">Hot-swap without restart:</b> Nafaq connects to {{ toHost }}, tells connected contacts, then drops the old relay.</span>
          </li>
          <li class="flex gap-2.5">
            <span class="nf-num mt-px">02</span>
            <span>Your Node ID, contacts and message history stay untouched.</span>
          </li>
          <li class="flex gap-2.5">
            <span class="nf-num mt-px">03</span>
            <span v-if="online.length">
              <b class="text-default">{{ plural(online.length, "online contact") }}</b> ({{ onlineNames }}) get your new relay before the old connection closes.
            </span>
            <span v-else>No contacts are online right now.</span>
          </li>
          <li class="flex gap-2.5">
            <span class="nf-num mt-px">04</span>
            <span>
              <b class="text-default">{{ plural(offlineCount, "offline contact") }}</b> learn it the next time either side connects. Only if you both switch relays while apart will you need to re-scan QRs.
            </span>
          </li>
        </ol>

        <p v-if="preset?.hasToken" class="flex items-start gap-2 text-[12px] text-muted">
          <StatusLed color="warning" size="sm" class="mt-[5px]" />
          <span>This relay uses an access token: contacts without it can't dial you first.</span>
        </p>
      </div>
    </template>

    <template #footer>
      <div class="flex w-full items-center gap-2">
        <p v-if="inCall" class="flex-1 text-[12px] text-warning">Blocked during an active call.</p>
        <span v-else class="flex-1" />
        <UButton label="Cancel" color="neutral" @click="open = false" />
        <UButton
          label="Switch relay"
          variant="solid"
          :loading="switching"
          :disabled="!preset || inCall || switching"
          @click="confirm"
        />
      </div>
    </template>
  </UModal>
</template>
