<script setup lang="ts">
import { ref, watch } from "vue";
import { useClipboard } from "@vueuse/core";
import { useQRCode } from "@vueuse/integrations/useQRCode";
import { useRelayConfig, type RelayPreset } from "~/composables/useRelayConfig";
import { relayHost } from "~/utils/format";

// A nafaq-relay-v1: setup QR for a saved relay, so a group adds it (and
// optionally this contact) in one scan.
const open = defineModel<boolean>("open", { required: true });
const { preset } = defineProps<{ preset: RelayPreset | null }>();

const { exportSetupUri } = useRelayConfig();
const { copy, copied } = useClipboard({ copiedDuring: 2000 });

const includeContact = ref(true);
const uri = ref("");
const error = ref<string | null>(null);
const qrDataUrl = useQRCode(uri, { width: 256, margin: 1, color: { dark: "#000", light: "#fff" } });

watch([open, includeContact, () => preset?.id], async ([isOpen, include, id]) => {
  if (!isOpen || !id) return;
  uri.value = "";
  error.value = null;
  try {
    const value = await exportSetupUri(id, include);
    if (open.value && preset?.id === id && includeContact.value === include) uri.value = value;
  } catch (e) {
    error.value = String(e);
  }
}, { immediate: true });
</script>

<template>
  <UModal
    v-model:open="open"
    title="Share relay setup"
    description="Scan on a family or team device to add this relay in one tap."
    :ui="{ content: 'md:max-w-[400px]' }"
  >
    <template #body>
      <div class="space-y-3.5">
        <div class="mx-auto flex w-fit justify-center rounded-[3px] bg-white p-3 shadow-(--nf-lcd-bezel)">
          <img v-if="uri && qrDataUrl" :src="qrDataUrl" alt="Relay setup QR code" class="size-[208px]" />
          <div v-else class="flex size-[208px] items-center justify-center font-mono text-xs text-black">
            {{ error ? "Unavailable" : "Generating..." }}
          </div>
        </div>

        <LcdReadout :bezel="false" class="truncate px-3 py-2 text-[11px] font-bold tracking-[0.06em]">
          <span class="text-lcd-dim">nafaq-relay-v1:</span>{{ relayHost(preset?.url) }}<span v-if="preset?.hasToken" class="text-lcd-dim"> · +token</span>
        </LcdReadout>

        <div class="divide-y divide-seam-soft font-mono text-[10px] font-bold tracking-[0.12em]">
          <p v-if="preset?.hasToken" class="flex justify-between gap-3 py-2">
            <span class="text-muted">ACCESS TOKEN</span>
            <span class="text-warning">INCLUDED — KEEP PRIVATE</span>
          </p>
          <label class="flex cursor-pointer items-center justify-between gap-3 py-2">
            <span class="text-muted">ALSO INCLUDE MY CONTACT ADDRESS</span>
            <USwitch v-model="includeContact" size="sm" />
          </label>
        </div>

        <UAlert v-if="error" color="error" variant="subtle" icon="i-lucide-triangle-alert" :description="error" />
      </div>
    </template>

    <template #footer>
      <div class="flex w-full gap-2">
        <UButton label="Close" color="neutral" class="flex-1" block @click="open = false" />
        <UButton
          variant="solid"
          class="flex-1"
          block
          :icon="copied ? 'i-lucide-check' : 'i-lucide-copy'"
          :label="copied ? 'Copied' : 'Copy setup link'"
          :disabled="!uri"
          @click="copy(uri)"
        />
      </div>
    </template>
  </UModal>
</template>
