<script setup lang="ts">
import { useQRCode } from "@vueuse/integrations/useQRCode";

const open = defineModel<boolean>('open', { required: true });

const { ticket, title = "Share connection", description = "Scan the QR or copy the connection string." } = defineProps<{
  ticket: string | null;
  title?: string;
  description?: string;
}>();

// useQRCode skips empty input and keeps its last value, so the template
// also checks `ticket` before showing the image.
const qrDataUrl = useQRCode(
  () => ticket ?? "",
  { width: 320, margin: 1, color: { dark: "#000", light: "#fff" } },
);

const { copy, copied } = useClipboard({ copiedDuring: 2000 });

function copyTicket() {
  if (ticket) copy(ticket);
}

function closeModal() {
  open.value = false;
}
</script>

<template>
  <UModal
    v-model:open="open"
    :title="title"
    :description="description"
  >
    <template #body>
      <div class="space-y-4">
        <!-- QR stays black on white for scanners, framed like a screen. -->
        <div class="mx-auto flex w-fit justify-center rounded-[3px] bg-white p-2 shadow-(--nf-lcd-bezel)">
          <img
            v-if="qrDataUrl && ticket"
            :src="qrDataUrl"
            alt="Connection QR code"
            class="h-[220px] w-[220px] sm:h-[240px] sm:w-[240px]"
          />
          <div
            v-else
            class="flex h-[220px] w-[220px] items-center justify-center text-center font-mono text-xs text-black sm:h-[240px] sm:w-[240px]"
          >
            QR unavailable
          </div>
        </div>

        <div>
          <p class="label mb-2">Connection string</p>
          <LcdReadout :bezel="false" class="max-h-20 overflow-y-auto p-2.5 text-[10px] leading-relaxed break-all select-text">
            {{ ticket || "Waiting for connection string..." }}
          </LcdReadout>
        </div>
      </div>
    </template>

    <template #footer>
      <div class="flex w-full gap-2">
        <UButton class="flex-1" block color="neutral" label="Close" @click="closeModal" />
        <UButton
          class="flex-1"
          block
          variant="solid"
          :icon="copied ? 'i-lucide-check' : 'i-lucide-copy'"
          :label="copied ? 'Copied' : 'Copy'"
          :disabled="!ticket"
          @click="copyTicket"
        />
      </div>
    </template>
  </UModal>
</template>
