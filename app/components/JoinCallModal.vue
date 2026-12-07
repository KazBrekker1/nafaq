<script setup lang="ts">
// Join a call from a `nafaq-call-v1:` ticket: pasted, or scanned as a QR.
const open = defineModel<boolean>("open", { required: true });
const { initialTicket = "" } = defineProps<{ initialTicket?: string }>();

const { joinCall, state } = useCall();

const CALL_TICKET_PREFIX = "nafaq-call-v1:";

const tab = ref<"paste" | "scan">("paste");
const ticketInput = ref("");
const error = ref<string | null>(null);
const showScanner = ref(false);

const tabs = [
  { label: "Paste ticket", value: "paste", icon: "i-lucide-clipboard-paste" },
  { label: "Scan QR", value: "scan", icon: "i-lucide-qr-code" },
];

watch(open, (isOpen) => {
  if (isOpen) {
    ticketInput.value = initialTicket;
    error.value = null;
    tab.value = "paste";
  }
});

// Opening the Scan tab opens the camera straight away.
watch(tab, (value) => {
  if (value === "scan" && open.value) showScanner.value = true;
});

function normalize(raw: string) {
  return raw.trim().replace(/\s+/g, "");
}

const ticketValid = computed(() => normalize(ticketInput.value).startsWith(CALL_TICKET_PREFIX));

function join(raw: string) {
  const ticket = normalize(raw);
  error.value = null;
  if (!ticket.startsWith(CALL_TICKET_PREFIX)) {
    error.value = "That isn't a call ticket. Call tickets start with nafaq-call-v1:";
    return;
  }
  if (state.value !== "idle") {
    error.value = "You're already in a call. Finish it first.";
    return;
  }
  // joinCall flips the state to "joining" synchronously, before /call mounts;
  // a failed join drops back to idle and /call returns home with a toast.
  void joinCall(ticket);
  open.value = false;
  navigateTo("/call");
}

function handleScan(scanned: string) {
  tab.value = "paste";
  ticketInput.value = scanned.trim();
  join(scanned);
}
</script>

<template>
  <UModal v-model:open="open" title="Join Call" description="Use a call ticket someone shared with you.">
    <template #body>
      <div class="space-y-4">
        <UTabs v-model="tab" :items="tabs" :content="false" class="w-full" />

        <div v-if="tab === 'paste'" class="space-y-2">
          <UTextarea
            v-model="ticketInput"
            :rows="3"
            autoresize
            placeholder="nafaq-call-v1:..."
            class="w-full"
            :ui="{ base: 'font-mono text-[12px] break-all' }"
            aria-label="Call ticket"
            @keydown.enter.prevent="join(ticketInput)"
          />
          <p class="text-[12px] text-muted">Paste the full ticket that starts with <span class="font-mono text-primary">nafaq-call-v1:</span></p>
        </div>

        <div v-else class="space-y-3 rounded-md border border-dashed border-seam px-4 py-5 text-center">
          <p class="text-[13px] text-muted">Point your camera at the call's QR code.</p>
          <UButton color="neutral" icon="i-lucide-camera" label="Open camera" @click="showScanner = true" />
        </div>

        <UAlert
          v-if="error"
          color="error"
          variant="subtle"
          icon="i-lucide-triangle-alert"
          :description="error"
        />
      </div>
    </template>

    <template #footer>
      <div class="flex w-full gap-2">
        <UButton label="Cancel" color="neutral" class="flex-1" block @click="open = false" />
        <UButton
          label="Join"
          icon="i-lucide-ticket"
          variant="solid"
          class="flex-1"
          block
          :disabled="!ticketValid"
          @click="join(ticketInput)"
        />
      </div>
    </template>
  </UModal>

  <QrScanner v-model:open="showScanner" @scan="handleScan" />
</template>
