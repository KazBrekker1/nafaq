<script setup lang="ts">
import type { DropdownMenuItem } from "@nuxt/ui";
import type { Contact } from "~/composables/useContacts";
import { formatRelativeTime, truncateNodeId } from "~/utils/format";

const { contacts, remove, rename, setBlocked } = useContacts();
const { isOnline } = usePresence();
const { nodeId } = useCall();
const { getShareAddress } = useRelayConfig();
const { requests, busy: requestBusy, acceptRequest, blockAndDelete } = useMessageRequests();
const toast = useToast();
const { isWide } = useLayoutBreakpoints();
const now = useNow({ scheduler: (cb) => useIntervalFn(cb, 60_000) });

// ── Own identity strip ─────────────────────────────────────
const qrModalOpen = ref(false);
const { copy: copyToClipboard, copied: nodeIdCopied } = useClipboard();
async function copyNodeId() {
  if (!nodeId.value) return;
  try {
    const share = await getShareAddress();
    await copyToClipboard(share.address || nodeId.value);
  } catch {
    await copyToClipboard(nodeId.value);
  }
}

function shortId(id: string) {
  return truncateNodeId(id).replace("...", "…");
}

const addModalOpen = ref(false);
const searchQuery = ref("");

function matchesSearch(c: Contact): boolean {
  const q = searchQuery.value.trim().toLowerCase();
  if (!q) return true;
  return c.display_name.toLowerCase().includes(q) || c.node_id.toLowerCase().includes(q);
}

const activeContacts = computed(() => contacts.value.filter(c => !c.blocked && matchesSearch(c)));
const blockedContacts = computed(() => contacts.value.filter(c => c.blocked && matchesSearch(c)));

// ── Selection: desktop (lg+) shows detail pane; mobile (<lg) opens slideover ──
const selectedId = ref<string | null>(null);
const mobileDetailOpen = ref(false);
const selectedContact = computed(() => contacts.value.find(c => c.node_id === selectedId.value));

watch(selectedContact, (c) => {
  if (!c) mobileDetailOpen.value = false;
});

function select(nodeId: string) {
  selectedId.value = nodeId;
  if (!isWide.value) mobileDetailOpen.value = true;
}

function rowClass(nodeId: string) {
  if (!isWide.value) return "";
  return nodeId === selectedId.value
    ? "bg-(--nf-row-selected) shadow-[inset_3px_0_0_var(--ui-color-primary-400)]"
    : "hover:bg-(--nf-row-hover)";
}

async function run(action: () => Promise<void>, failure: string) {
  try {
    await action();
  } catch (e) {
    toast.add({ title: failure, description: String(e), color: "error" });
  }
}

// ── Remove: two-step (arm, then confirm within a few seconds) ──
const confirmingRemove = ref<string | null>(null);
const { start: startDisarm, stop: stopDisarm } = useTimeoutFn(() => {
  confirmingRemove.value = null;
}, 3000, { immediate: false });

function onRemove(nodeId: string) {
  if (confirmingRemove.value === nodeId) {
    stopDisarm();
    confirmingRemove.value = null;
    void run(() => remove(nodeId), "Could not remove contact");
    return;
  }
  confirmingRemove.value = nodeId;
  startDisarm();
}

// ── Rename ─────────────────────────────────────────────────
const renaming = ref<Contact | null>(null);
const renameInput = ref("");
const renameSaving = ref(false);
const renameOpen = computed({
  get: () => renaming.value !== null,
  set: (open: boolean) => { if (!open) renaming.value = null; },
});

function startRename(contact: Contact) {
  renaming.value = contact;
  renameInput.value = contact.display_name;
}

async function saveRename() {
  const contact = renaming.value;
  const name = renameInput.value.trim();
  if (!contact || !name || renameSaving.value) return;
  renameSaving.value = true;
  await run(async () => {
    await rename(contact.node_id, name);
    renaming.value = null;
  }, "Could not rename contact");
  renameSaving.value = false;
}

function toggleBlocked(contact: Contact) {
  const blocking = !contact.blocked;
  void run(async () => {
    await setBlocked(contact.node_id, blocking);
    toast.add({ title: blocking ? `Blocked ${contact.display_name}` : `Unblocked ${contact.display_name}` });
  }, blocking ? "Could not block contact" : "Could not unblock contact");
}

function menuItems(contact: Contact): DropdownMenuItem[] {
  return [
    { label: "Rename", icon: "i-lucide-pencil", onSelect: () => startRename(contact) },
    { label: "Block", icon: "i-lucide-ban", color: "error", onSelect: () => toggleBlocked(contact) },
  ];
}
</script>

<template>
  <!-- Phones and md: the list, with each row's actions inline. From lg: the
       list column (rows select) beside the selected contact's details. -->
  <div class="mx-auto min-h-full max-w-2xl bg-default pb-6 md:max-w-none lg:grid lg:h-full lg:min-h-0 lg:grid-cols-[320px_minmax(0,1fr)] lg:pb-0">
    <section class="lg:flex lg:min-h-0 lg:flex-col lg:border-r lg:border-seam">
      <PaneHeader index="02" label="Contacts">
        <template #actions>
          <UButton size="xs" variant="solid" icon="i-lucide-plus" label="Add" @click="() => { addModalOpen = true }" />
        </template>
      </PaneHeader>

      <div class="lg:min-h-0 lg:flex-1 lg:overflow-y-auto lg:pb-4">
        <!-- You: own node ID + add -->
        <div class="flex items-center gap-2.5 border-b border-seam-soft px-4 py-3">
          <button
            type="button"
            class="nf-lcd nf-lcd--flat flex h-[40px] min-w-0 flex-1 items-center gap-2 px-2.5 text-[11px] font-bold tracking-[0.12em] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
            :disabled="!nodeId"
            aria-label="Show my node ID as a QR code"
            @click="() => { qrModalOpen = true }"
          >
            <span class="text-lcd-dim">YOU</span>
            <span class="truncate uppercase">{{ nodeId ? shortId(nodeId) : "—" }}</span>
            <span class="flex-1" />
            <UIcon name="i-lucide-qr-code" class="size-[14px] shrink-0 text-lcd-dim" />
          </button>
          <UButton
            size="sm"
            color="neutral"
            :icon="nodeIdCopied ? 'i-lucide-check' : 'i-lucide-copy'"
            :aria-label="nodeIdCopied ? 'Node ID copied' : 'Copy my node ID'"
            :disabled="!nodeId"
            @click="copyNodeId"
          />
          <UButton size="sm" variant="solid" icon="i-lucide-plus" label="Add" class="md:hidden" @click="() => { addModalOpen = true }" />
        </div>

        <!-- Search -->
        <div v-if="contacts.length > 0" class="border-b border-seam-soft px-4 py-2.5">
          <UInput
            v-model="searchQuery"
            icon="i-lucide-search"
            placeholder="Search contacts…"
            aria-label="Search contacts"
            size="sm"
            class="w-full"
          >
            <template v-if="searchQuery" #trailing>
              <UButton
                icon="i-lucide-x"
                size="xs"
                variant="link"
                color="neutral"
                aria-label="Clear search"
                @click="searchQuery = ''"
              />
            </template>
          </UInput>
        </div>

        <!-- ── 01 REQUESTS ── -->
        <PanelSection
          v-if="requests.length > 0"
          :index="1"
          label="Requests"
          priority
          :count="requests.length"
          class="pt-4"
          header-class="px-4 mb-2"
        >
          <ul class="divide-y divide-seam-soft border-y border-seam-soft">
            <li
              v-for="item in requests"
              :key="item.peerId"
              class="flex items-center gap-3 bg-primary/5 px-4 py-3 shadow-[inset_2px_0_0_var(--ui-primary)]"
            >
              <NuxtLink
                :to="`/dm/${item.peerId}`"
                class="flex min-w-0 flex-1 items-center gap-3 rounded-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
              >
                <MonoAvatar request />
                <div class="min-w-0 flex-1">
                  <p class="truncate font-mono text-[13px] font-bold tracking-[0.04em] text-highlighted">{{ shortId(item.peerId) }}</p>
                  <p class="mt-0.5 truncate text-[12px] text-muted">
                    Sent you a message<template v-if="item.lastMessage"> · {{ formatRelativeTime(item.lastMessage.timestamp, now.getTime()) }}</template>
                  </p>
                </div>
              </NuxtLink>
              <UButton
                size="sm"
                variant="solid"
                label="Accept"
                :loading="requestBusy === item.peerId"
                :disabled="requestBusy !== null"
                @click="acceptRequest(item.peerId)"
              />
              <UButton
                size="sm"
                color="error"
                icon="i-lucide-ban"
                aria-label="Block and delete"
                :disabled="requestBusy !== null"
                @click="blockAndDelete(item.peerId)"
              />
            </li>
          </ul>
        </PanelSection>

        <!-- ── 02 TRUSTED ── -->
        <PanelSection :index="2" label="Trusted" :count="activeContacts.length" class="pt-5" header-class="px-4 mb-2">
          <UEmpty
            v-if="activeContacts.length === 0"
            :title="searchQuery.trim() ? 'No matching contacts' : 'No contacts yet'"
            :description="searchQuery.trim() ? 'Try another name or node ID.' : 'Tap Add to save a contact.'"
            class="mx-4 rounded-md border border-dashed border-seam py-8"
          >
            <template #leading>
              <NafaqMark state="empty" :size="64" decorative />
            </template>
          </UEmpty>

          <ul v-else class="divide-y divide-seam-soft border-y border-seam-soft">
            <li
              v-for="contact in activeContacts"
              :key="contact.node_id"
              class="relative flex min-h-[68px] items-center gap-3 px-4 py-3 transition-colors"
              :class="rowClass(contact.node_id)"
            >
              <!-- Row select button: on lg+ selects detail pane, on <lg opens detail slideover. -->
              <button
                type="button"
                class="flex min-w-0 flex-1 items-center gap-3 text-left focus-visible:outline-none lg:after:absolute lg:after:inset-0 lg:focus-visible:after:outline-2 lg:focus-visible:after:-outline-offset-2 lg:focus-visible:after:outline-primary"
                :aria-current="isWide && contact.node_id === selectedId ? 'true' : undefined"
                @click="select(contact.node_id)"
              >
                <MonoAvatar :name="contact.display_name" :led="isOnline(contact.node_id) ? 'success' : 'off'" />

                <div class="min-w-0 flex-1">
                  <p
                    class="truncate text-[15px] font-bold"
                    :class="isWide && contact.node_id === selectedId ? 'text-primary dark:text-(--ui-color-primary-200)' : 'text-highlighted'"
                  >
                    {{ contact.display_name }}
                  </p>
                  <p class="mt-1 flex items-center gap-2 font-mono text-[10px] font-semibold tracking-[0.06em] text-dimmed">
                    <span class="truncate">{{ shortId(contact.node_id) }}</span>
                    <span v-if="contact.relay_url" class="shrink-0 text-primary">OWN RELAY</span>
                    <span :class="isOnline(contact.node_id) ? 'text-success' : ''">{{ isOnline(contact.node_id) ? "● ON" : "OFF" }}</span>
                  </p>
                </div>
              </button>

              <!-- Presence (the LED) is a soft hint, not a hard gate: opening a DM
                   dials on demand and succeeds even when presence lags, so the
                   actions stay enabled. -->
              <KeyWell role="group" :aria-label="`Actions for ${contact.display_name}`" class="shrink-0 lg:hidden">
                <UButton
                  size="sm"
                  color="neutral"
                  icon="i-lucide-message-square"
                  class="w-[36px]"
                  :aria-label="`Message ${contact.display_name}`"
                  :to="`/dm/${contact.node_id}`"
                />
                <UButton
                  size="sm"
                  color="neutral"
                  icon="i-lucide-phone"
                  class="w-[36px]"
                  :aria-label="`Voice call ${contact.display_name}`"
                  :to="`/dm/${contact.node_id}?call=1&audio=1`"
                />
                <UDropdownMenu :items="menuItems(contact)" :content="{ align: 'end' }">
                  <UButton size="sm" color="neutral" icon="i-lucide-ellipsis" class="w-[36px]" :aria-label="`More actions for ${contact.display_name}`" />
                </UDropdownMenu>
                <UTooltip :text="confirmingRemove === contact.node_id ? 'Tap again to remove' : 'Remove'">
                  <UButton
                    size="sm"
                    color="error"
                    :variant="confirmingRemove === contact.node_id ? 'solid' : 'subtle'"
                    :icon="confirmingRemove === contact.node_id ? 'i-lucide-trash-2' : 'i-lucide-x'"
                    class="w-[36px]"
                    :aria-label="confirmingRemove === contact.node_id ? `Confirm remove ${contact.display_name}` : `Remove ${contact.display_name}`"
                    @click="onRemove(contact.node_id)"
                  />
                </UTooltip>
              </KeyWell>
            </li>
          </ul>
        </PanelSection>

        <!-- ── 03 BLOCKED ── -->
        <PanelSection
          v-if="blockedContacts.length > 0"
          :index="3"
          label="Blocked"
          :count="blockedContacts.length"
          class="pt-5"
          header-class="px-4 mb-2"
        >
          <ul class="divide-y divide-seam-soft border-y border-seam-soft">
            <li
              v-for="contact in blockedContacts"
              :key="contact.node_id"
              class="relative flex items-center gap-3 px-4 py-3 transition-colors"
              :class="rowClass(contact.node_id)"
            >
              <button
                type="button"
                class="flex min-w-0 flex-1 items-center gap-3 text-left focus-visible:outline-none lg:after:absolute lg:after:inset-0 lg:focus-visible:after:outline-2 lg:focus-visible:after:-outline-offset-2 lg:focus-visible:after:outline-primary"
                :aria-current="isWide && contact.node_id === selectedId ? 'true' : undefined"
                @click="select(contact.node_id)"
              >
                <MonoAvatar :name="contact.display_name" size="sm" class="opacity-60" />
                <div class="min-w-0 flex-1 opacity-70">
                  <p class="truncate text-[14px] font-bold text-highlighted">{{ contact.display_name }}</p>
                  <p class="truncate font-mono text-[10px] tracking-[0.06em] text-dimmed">{{ shortId(contact.node_id) }}</p>
                </div>
              </button>
              <UButton size="sm" color="neutral" label="Unblock" class="relative" @click="toggleBlocked(contact)" />
              <UTooltip :text="confirmingRemove === contact.node_id ? 'Tap again to remove' : 'Remove'">
                <UButton
                  size="sm"
                  color="error"
                  :variant="confirmingRemove === contact.node_id ? 'solid' : 'subtle'"
                  :icon="confirmingRemove === contact.node_id ? 'i-lucide-trash-2' : 'i-lucide-x'"
                  class="relative lg:hidden"
                  :aria-label="confirmingRemove === contact.node_id ? `Confirm remove ${contact.display_name}` : `Remove ${contact.display_name}`"
                  @click="onRemove(contact.node_id)"
                />
              </UTooltip>
            </li>
          </ul>
        </PanelSection>
      </div>
    </section>

    <!-- lg: the selected contact, or an empty pane -->
    <section v-if="isWide" class="hidden min-h-0 flex-col lg:flex" aria-label="Contact details">
      <ContactDetailPane
        v-if="selectedContact"
        :contact="selectedContact"
        :online="isOnline(selectedContact.node_id)"
        :confirming-remove="confirmingRemove === selectedContact.node_id"
        @rename="startRename(selectedContact)"
        @toggle-blocked="toggleBlocked(selectedContact)"
        @remove="onRemove(selectedContact.node_id)"
      />
      <div v-else class="nf-dotgrid flex flex-1 flex-col items-center justify-center gap-[18px] px-6 text-center">
        <LcdReadout class="flex flex-col items-center gap-3 px-[22px] py-4">
          <UIcon name="i-lucide-users" class="size-7" />
          <span class="text-[11px] leading-none font-bold tracking-[0.24em]">NO CONTACT SELECTED</span>
        </LcdReadout>
        <p class="max-w-[300px] text-[14px] text-muted">Pick a contact to see their node ID and options.</p>
      </div>
    </section>

    <AddContactModal v-model:open="addModalOpen" />
    <NodeIdQrModal v-model:open="qrModalOpen" />

    <!-- Mobile (<lg) contact detail slideover -->
    <USlideover
      v-if="!isWide"
      v-model:open="mobileDetailOpen"
      :title="selectedContact?.display_name ?? 'Contact'"
      side="right"
    >
      <template #body>
        <ContactDetailPane
          v-if="selectedContact"
          :contact="selectedContact"
          :online="isOnline(selectedContact.node_id)"
          :confirming-remove="confirmingRemove === selectedContact.node_id"
          hide-header
          @rename="startRename(selectedContact)"
          @toggle-blocked="toggleBlocked(selectedContact)"
          @remove="onRemove(selectedContact.node_id)"
        />
      </template>
    </USlideover>

    <UModal v-model:open="renameOpen" title="Rename contact" :ui="{ content: 'md:max-w-[400px]' }">
      <template #body>
        <form @submit.prevent="saveRename">
          <UInput v-model="renameInput" :maxlength="64" placeholder="Display name" class="w-full" autofocus />
        </form>
      </template>
      <template #footer>
        <div class="flex w-full gap-2">
          <UButton label="Cancel" color="neutral" class="flex-1" block @click="renameOpen = false" />
          <UButton label="Save" variant="solid" class="flex-1" block :loading="renameSaving" :disabled="!renameInput.trim()" @click="saveRename" />
        </div>
      </template>
    </UModal>

  </div>
</template>
