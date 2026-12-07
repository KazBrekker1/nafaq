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
  { label: "Paste ticket", value: "paste", icon: "i-heroicons-clipboard-document" },
  { label: "Scan QR", value: "scan", icon: "i-heroicons-qr-code" },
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
            class="w-full font-mono"
            @keydown.enter.prevent="join(ticketInput)"
          />
          <p class="text-[10px] text-dimmed">Paste the full ticket that starts with <span class="font-mono">nafaq-call-v1:</span></p>
        </div>

        <div v-else class="space-y-2 text-center">
          <p class="text-xs text-muted">Point your camera at the call's QR code.</p>
          <UButton icon="i-heroicons-camera" label="Open camera" @click="showScanner = true" />
        </div>

        <UAlert
          v-if="error"
          color="error"
          variant="subtle"
          icon="i-heroicons-exclamation-triangle"
          :description="error"
        />
      </div>
    </template>

    <template #footer>
      <UFieldGroup class="w-full">
        <UButton
          label="Join"
          icon="i-heroicons-phone-arrow-down-left"
          class="flex-1"
          block
          :disabled="!ticketValid"
          @click="join(ticketInput)"
        />
        <UButton label="Cancel" variant="outline" class="flex-1" block @click="open = false" />
      </UFieldGroup>
    </template>
  </UModal>

  <QrScanner v-model:open="showScanner" @scan="handleScan" />
</template>
