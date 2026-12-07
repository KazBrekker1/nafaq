<script setup lang="ts">
const { ticket, state } = defineProps<{ ticket: string | null; state: string }>();

const { copy, copied } = useClipboard({ copiedDuring: 2000 });
const showShareModal = ref(false);

function copyTicket() {
  if (ticket) copy(ticket);
}
</script>

<template>
  <div>
    <div class="mb-2.5 flex items-center gap-2">
      <span class="nf-num nf-num--primary" aria-hidden="true">01</span>
      <span class="label text-primary">Share this ticket</span>
      <span class="nf-rule" aria-hidden="true" />
    </div>
    <p v-if="state === 'creating'" class="font-mono text-[11px] tracking-[0.14em] text-muted">CREATING…</p>
    <p v-else-if="!ticket" class="text-[13px] text-muted">
      Ticket unavailable — waiting for relay recovery.
    </p>
    <div v-else class="space-y-3">
      <LcdReadout :bezel="false" class="max-h-24 overflow-y-auto p-2.5 text-[10px] leading-relaxed break-all select-text">{{ ticket }}</LcdReadout>
      <div class="flex gap-2">
        <UButton
          class="flex-1 justify-center"
          variant="solid"
          :icon="copied ? 'i-lucide-check' : 'i-lucide-copy'"
          :label="copied ? 'Copied' : 'Copy'"
          @click="copyTicket"
        />
        <UButton
          class="flex-1 justify-center"
          color="neutral"
          icon="i-lucide-qr-code"
          label="Show QR"
          @click="() => { showShareModal = true }"
        />
      </div>
      <p class="flex items-center justify-center gap-2 font-mono text-[10px] font-bold uppercase tracking-[0.14em] text-muted">
        <StatusLed color="primary" blink />
        Waiting for peer
      </p>
    </div>

    <ConnectionShareModal
      v-model:open="showShareModal"
      :ticket="ticket"
      title="Share this ticket"
      description="Open a larger QR code or copy the full ticket."
    />
  </div>
</template>
