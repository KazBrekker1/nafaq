<script setup lang="ts">
import { useQRCode } from "@vueuse/integrations/useQRCode";

const open = defineModel<boolean>("open", { required: true });
const { nodeId } = useCall();

const qrDataUrl = useQRCode(
  computed(() => nodeId.value || ""),
  { width: 256, margin: 1, color: { dark: "#000", light: "#fff" } }
);

function closeModal() {
  open.value = false;
}
</script>

<template>
  <UModal
    v-model:open="open"
    title="Node ID"
    description="Scan to add this device as a contact."
    :ui="{ content: 'md:max-w-[400px]' }"
  >
    <template #body>
      <div class="space-y-4">
        <div class="mx-auto flex w-fit justify-center rounded-[3px] bg-white p-3 shadow-(--nf-lcd-bezel)">
          <img
            v-if="qrDataUrl && nodeId"
            :src="qrDataUrl"
            alt="Node ID QR code"
            class="size-[208px]"
          />
          <div
            v-else
            class="flex size-[208px] items-center justify-center text-center font-mono text-xs text-black"
          >
            {{ nodeId ? "Generating..." : "No node ID" }}
          </div>
        </div>
        <LcdReadout :bezel="false" class="px-3 py-2.5 text-center text-[11px] leading-[1.65] font-bold tracking-[0.08em] break-all select-text">
          {{ nodeId || "—" }}
        </LcdReadout>
      </div>
    </template>

    <template #footer>
      <UButton label="Close" color="neutral" block @click="closeModal" />
    </template>
  </UModal>
</template>
