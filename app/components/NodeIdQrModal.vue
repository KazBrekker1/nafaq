<script setup lang="ts">
import { useQRCode } from "@vueuse/integrations/useQRCode";
import type { ShareAddress } from "~/composables/useRelayConfig";
import { relayHost } from "~/utils/format";

// Your contact address as a QR: the bare node ID on the Nafaq relay, or
// nafaq:<id>@<relay host> on your own. Never an IP address.
const open = defineModel<boolean>("open", { required: true });
const { nodeId } = useCall();
const { relayUrl } = useNodeRuntime();
const { getShareAddress } = useRelayConfig();
const { copy: copyAddress, copied: addressCopied } = useClipboard({ copiedDuring: 2000 });
const { copy: copyNodeId, copied: nodeIdCopied } = useClipboard({ copiedDuring: 2000 });

const share = ref<ShareAddress | null>(null);

watch([open, relayUrl, nodeId], async ([isOpen]) => {
  if (!isOpen) return;
  try {
    share.value = await getShareAddress();
  } catch (e) {
    console.warn("[qr] get_share_address failed:", e);
    share.value = null;
  }
}, { immediate: true });

// Falls back to the bare node ID until the address loads.
const address = computed(() => share.value?.address ?? nodeId.value ?? "");
const qrDataUrl = useQRCode(address, { width: 256, margin: 1, color: { dark: "#000", light: "#fff" } });
</script>

<template>
  <UModal
    v-model:open="open"
    title="Your address"
    description="Scan to add this device as a contact."
    :ui="{ content: 'md:max-w-[400px]' }"
  >
    <template #body>
      <div class="space-y-3.5">
        <div class="mx-auto flex w-fit justify-center rounded-[3px] bg-white p-3 shadow-(--nf-lcd-bezel)">
          <img v-if="qrDataUrl && address" :src="qrDataUrl" alt="Contact address QR code" class="size-[208px]" />
          <div v-else class="flex size-[208px] items-center justify-center text-center font-mono text-xs text-black">
            {{ nodeId ? "Generating..." : "No node ID" }}
          </div>
        </div>
        <LcdReadout :bezel="false" class="px-3 py-2.5 text-center text-[11px] leading-[1.65] font-bold tracking-[0.08em] break-all select-text">
          {{ address || "—" }}
        </LcdReadout>
        <div v-if="share?.isCustomRelay" class="divide-y divide-seam-soft font-mono text-[10px] font-bold tracking-[0.12em]">
          <p class="flex justify-between gap-3 py-2">
            <span class="text-muted">RELAY</span>
            <span class="truncate text-primary">{{ relayHost(share.relayUrl) }}</span>
          </p>
          <p class="flex justify-between gap-3 py-2">
            <span class="text-muted">LAN / PUBLIC IPs</span>
            <span class="text-success">NOT INCLUDED</span>
          </p>
        </div>
        <p class="text-[12px] text-muted">Safe to screenshot: it holds only your Node ID{{ share?.isCustomRelay ? " and relay hostname" : "" }}.</p>
      </div>
    </template>

    <template #footer>
      <div class="flex w-full gap-2">
        <UButton
          variant="solid"
          class="flex-1"
          block
          :icon="addressCopied ? 'i-lucide-check' : 'i-lucide-copy'"
          :label="addressCopied ? 'Copied' : 'Copy address'"
          :disabled="!address"
          @click="copyAddress(address)"
        />
        <UButton
          v-if="share?.isCustomRelay"
          color="neutral"
          class="flex-1"
          block
          :icon="nodeIdCopied ? 'i-lucide-check' : 'i-lucide-copy'"
          :label="nodeIdCopied ? 'Copied' : 'Node ID only'"
          @click="copyNodeId(share.nodeId)"
        />
      </div>
    </template>
  </UModal>
</template>
