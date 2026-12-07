<script setup lang="ts">
const open = defineModel<boolean>('open', { required: true });

const { add } = useContacts();
const { joinCall, state: callState } = useCall();

const nodeIdInput = ref("");
const nameInput = ref("");
const saving = ref(false);
const error = ref<string | null>(null);
const showScanner = ref(false);

function close() {
  open.value = false;
}

watch(() => open.value, (isOpen) => {
  if (isOpen) {
    nodeIdInput.value = "";
    nameInput.value = "";
    error.value = null;
    showScanner.value = false;
  }
});

// A call ticket pasted or scanned here by mistake: offer to join instead.
const CALL_TICKET_PREFIX = "nafaq-call-v1:";
const pastedCallTicket = computed(() => {
  const value = nodeIdInput.value.trim().replace(/\s+/g, "");
  return value.startsWith(CALL_TICKET_PREFIX) ? value : null;
});

function joinInstead() {
  const ticket = pastedCallTicket.value;
  if (!ticket) return;
  if (callState.value !== "idle") {
    error.value = "You're already in a call. Finish it first.";
    return;
  }
  void joinCall(ticket);
  close();
  navigateTo("/call");
}

function handleScan(scanned: string) {
  nodeIdInput.value = scanned.trim();
  showScanner.value = false;
}

async function handleSave() {
  // Enter in either field and the Save button all land here — ignore repeats
  // while a save is in flight.
  if (saving.value) return;
  error.value = null;
  const nodeId = nodeIdInput.value.trim();
  const displayName = nameInput.value.trim();

  if (!nodeId) {
    error.value = "Node ID is required.";
    return;
  }
  if (pastedCallTicket.value) {
    error.value = "That's a call ticket, not a node ID.";
    return;
  }

  saving.value = true;
  try {
    await add({
      node_id: nodeId,
      display_name: displayName || nodeId.slice(0, 12),
      added_at: Date.now(),
      last_seen: 0,
      source: "manual",
    });
    close();
  } catch (e) {
    error.value = `Failed to save contact: ${e}`;
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <UModal v-model:open="open" title="Add Contact">
    <template #body>
      <div class="space-y-4">

        <!-- Node ID input -->
        <UFormField label="Node ID" :ui="{ label: 'label mb-1.5' }">
          <div class="flex w-full gap-2">
            <UInput
              v-model="nodeIdInput"
              placeholder="Paste node ID..."
              class="min-w-0 flex-1"
              :ui="{ base: 'font-mono text-[13px]' }"
              @keydown.enter="handleSave"
            />
            <UButton
              icon="i-lucide-qr-code"
              color="neutral"
              aria-label="Scan QR code"
              @click="() => { showScanner = true }"
            />
          </div>
        </UFormField>

        <UAlert
          v-if="pastedCallTicket"
          color="primary"
          variant="subtle"
          icon="i-lucide-phone"
          title="This is a call ticket"
          description="It lets you join someone's call. It isn't a contact."
          :actions="[{ label: 'Join this call instead', color: 'primary', variant: 'solid', onClick: joinInstead }]"
        />

        <!-- Display name input -->
        <UFormField label="Display Name" :ui="{ label: 'label mb-1.5' }">
          <UInput
            v-model="nameInput"
            placeholder="Optional name..."
            class="w-full"
            @keydown.enter="handleSave"
          />
        </UFormField>

        <!-- Error -->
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
        <UButton
          label="Cancel"
          color="neutral"
          class="flex-1 justify-center"
          @click="close"
        />
        <UButton
          label="Save"
          variant="solid"
          icon="i-lucide-user-plus"
          class="flex-1 justify-center"
          :loading="saving"
          :disabled="saving || !nodeIdInput.trim() || !!pastedCallTicket"
          @click="handleSave"
        />
      </div>
    </template>
  </UModal>

  <!-- QR Scanner (rendered outside modal) -->
  <QrScanner
    v-model:open="showScanner"
    @scan="handleScan"
  />
</template>
