<script setup lang="ts">
import { RELAY_SETUP_PREFIX, type ParsedRelaySetup } from "~/composables/useRelayConfig";

const open = defineModel<boolean>('open', { required: true });

const { add } = useContacts();
const { joinCall, state: callState } = useCall();
const { parseContactAddress, parseSetupUri } = useRelayConfig();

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

// A relay setup link: offer to set the relay up in Settings, and to add the
// contact it carries.
const pastedRelaySetup = computed(() => {
  const value = nodeIdInput.value.trim();
  return value.startsWith(RELAY_SETUP_PREFIX) ? value : null;
});
const relaySetup = ref<ParsedRelaySetup | null>(null);
watch(pastedRelaySetup, async (uri) => {
  relaySetup.value = null;
  if (!uri) return;
  try {
    const parsed = await parseSetupUri(uri);
    if (pastedRelaySetup.value === uri) relaySetup.value = parsed;
  } catch (e) {
    error.value = String(e);
  }
});

function setUpRelay() {
  const uri = pastedRelaySetup.value;
  if (!uri) return;
  close();
  navigateTo({ path: "/settings", query: { relaySetup: uri } });
}

function addBundledContact() {
  const setup = relaySetup.value;
  const nodeId = setup?.contactNodeId;
  if (!setup || !nodeId) return;
  nameInput.value ||= setup.contactName ?? "";
  void run(() => saveContact(nodeId, setup.url));
}

const relaySetupActions = computed(() => [
  { label: "Set up relay", color: "primary" as const, variant: "solid" as const, onClick: setUpRelay },
  ...(relaySetup.value?.contactNodeId
    ? [{ label: `Add ${relaySetup.value.contactName || "contact"}`, color: "neutral" as const, variant: "subtle" as const, onClick: addBundledContact }]
    : []),
]);

function handleScan(scanned: string) {
  nodeIdInput.value = scanned.trim();
  showScanner.value = false;
}

async function run(task: () => Promise<void>) {
  // Enter in either field and the Save button all land here — ignore repeats
  // while a save is in flight.
  if (saving.value) return;
  saving.value = true;
  error.value = null;
  try {
    await task();
  } catch (e) {
    error.value = `Failed to save contact: ${e}`;
  } finally {
    saving.value = false;
  }
}

async function saveContact(nodeId: string, relayUrl: string | null) {
  await add({
    node_id: nodeId,
    display_name: nameInput.value.trim() || nodeId.slice(0, 12),
    added_at: Date.now(),
    last_seen: 0,
    source: "manual",
    relay_url: relayUrl,
  });
  close();
}

function handleSave() {
  const input = nodeIdInput.value.trim();
  if (!input) {
    error.value = "Node ID is required.";
    return;
  }
  if (pastedCallTicket.value) {
    error.value = "That's a call ticket, not a node ID.";
    return;
  }
  if (pastedRelaySetup.value) {
    error.value = "That's a relay setup link, not a contact address.";
    return;
  }
  // Bare node IDs and nafaq:<id>@<relay host> both work.
  void run(async () => {
    const { nodeId, relayUrl } = await parseContactAddress(input);
    await saveContact(nodeId, relayUrl);
  });
}
</script>

<template>
  <UModal v-model:open="open" title="Add Contact">
    <template #body>
      <div class="space-y-4">

        <!-- Node ID input -->
        <UFormField label="Node ID or address" :ui="{ label: 'label mb-1.5' }">
          <div class="flex w-full gap-2">
            <UInput
              v-model="nodeIdInput"
              placeholder="Node ID or nafaq: address..."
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

        <UAlert
          v-if="pastedRelaySetup"
          color="primary"
          variant="subtle"
          icon="i-lucide-radio-tower"
          title="This is a relay setup link"
          :description="relaySetup?.contactNodeId ? 'It sets up a relay, and carries a contact you can add.' : 'It sets up a relay. It isn\'t a contact.'"
          :actions="relaySetupActions"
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
          :disabled="saving || !nodeIdInput.trim() || !!pastedCallTicket || !!pastedRelaySetup"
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
