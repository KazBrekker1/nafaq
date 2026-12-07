<script setup lang="ts">
import type { DropdownMenuItem } from "@nuxt/ui";
import type { Contact } from "~/composables/useContacts";
import { truncateNodeId, avatarLetter } from "~/utils/format";

const { contacts, remove, rename, setBlocked } = useContacts();
const { isOnline } = usePresence();
const toast = useToast();

const addModalOpen = ref(false);

const activeContacts = computed(() => contacts.value.filter(c => !c.blocked));
const blockedContacts = computed(() => contacts.value.filter(c => c.blocked));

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
    { label: "Rename", icon: "i-heroicons-pencil-square", onSelect: () => startRename(contact) },
    { label: "Block", icon: "i-heroicons-no-symbol", color: "error", onSelect: () => toggleBlocked(contact) },
  ];
}
</script>

<template>
  <div class="min-h-full bg-default pb-4">

    <!-- Header -->
    <div class="sticky top-0 z-10 flex items-center justify-between border-b-2 border-default bg-default px-4 py-3">
      <h1 class="label" style="letter-spacing: 4px;">Contacts</h1>
      <UButton
        label="Add"
        icon="i-heroicons-plus"
        color="primary"
        variant="solid"
        @click="() => { addModalOpen = true }"
      />
    </div>

    <div class="mx-auto max-w-xl">

      <!-- Identity card -->
      <section class="border-b-2 border-default">
        <IdentityCard class="px-4 py-4 sm:px-6" />
      </section>

      <!-- Contact list -->
      <section>
        <UEmpty
          v-if="activeContacts.length === 0"
          icon="i-heroicons-user-group"
          title="No contacts yet"
          description="Tap Add to save a contact."
          class="mx-4 my-6 sm:mx-6"
        />

        <div
          v-for="contact in activeContacts"
          :key="contact.node_id"
          class="border-b border-muted px-4 py-3 sm:px-6"
        >
          <div class="flex items-center gap-3">
            <UChip
              :color="isOnline(contact.node_id) ? 'success' : 'neutral'"
              position="bottom-right"
              inset
            >
              <UAvatar :text="avatarLetter(contact.display_name)" size="md" />
            </UChip>

            <!-- Name + node ID -->
            <div class="min-w-0 flex-1">
              <div class="flex items-center gap-2">
                <span class="truncate text-sm font-bold text-highlighted">{{ contact.display_name }}</span>
                <span class="shrink-0 text-xs text-dimmed">{{ isOnline(contact.node_id) ? 'online' : 'offline' }}</span>
              </div>
              <p class="truncate text-xs text-muted">
                {{ truncateNodeId(contact.node_id) }}
              </p>
            </div>

            <!-- Presence (the online dot) is a soft hint, not a hard gate:
                 opening a DM dials on demand and succeeds even when presence
                 lags, so the actions stay enabled. -->
            <UFieldGroup class="shrink-0">
              <UTooltip text="Message">
                <UButton icon="i-heroicons-envelope" aria-label="Message" :to="`/dm/${contact.node_id}`" />
              </UTooltip>
              <UTooltip text="Call">
                <UButton icon="i-heroicons-phone" aria-label="Call" :to="`/dm/${contact.node_id}?call=1`" />
              </UTooltip>
              <UDropdownMenu :items="menuItems(contact)" :content="{ align: 'end' }">
                <UButton icon="i-heroicons-ellipsis-vertical" color="neutral" variant="subtle" aria-label="More actions" />
              </UDropdownMenu>
              <UTooltip :text="confirmingRemove === contact.node_id ? 'Tap again to remove' : 'Remove'">
                <UButton
                  :icon="confirmingRemove === contact.node_id ? 'i-heroicons-trash' : 'i-heroicons-x-mark'"
                  color="error"
                  :variant="confirmingRemove === contact.node_id ? 'solid' : 'ghost'"
                  :aria-label="confirmingRemove === contact.node_id ? 'Confirm remove' : 'Remove'"
                  @click="onRemove(contact.node_id)"
                />
              </UTooltip>
            </UFieldGroup>
          </div>
        </div>
      </section>

      <!-- Blocked -->
      <section v-if="blockedContacts.length > 0" class="mt-6">
        <p class="label border-b border-muted px-4 py-2 sm:px-6">BLOCKED</p>
        <div
          v-for="contact in blockedContacts"
          :key="contact.node_id"
          class="flex items-center gap-3 border-b border-muted px-4 py-3 opacity-70 sm:px-6"
        >
          <UAvatar :text="avatarLetter(contact.display_name)" size="sm" />
          <div class="min-w-0 flex-1">
            <p class="truncate text-xs font-bold text-highlighted">{{ contact.display_name }}</p>
            <p class="truncate text-[10px] text-muted">{{ truncateNodeId(contact.node_id) }}</p>
          </div>
          <UButton size="xs" variant="subtle" label="Unblock" @click="toggleBlocked(contact)" />
          <UButton
            size="xs"
            color="error"
            :variant="confirmingRemove === contact.node_id ? 'solid' : 'ghost'"
            :icon="confirmingRemove === contact.node_id ? 'i-heroicons-trash' : 'i-heroicons-x-mark'"
            :aria-label="confirmingRemove === contact.node_id ? 'Confirm remove' : 'Remove'"
            @click="onRemove(contact.node_id)"
          />
        </div>
      </section>

    </div>

    <AddContactModal v-model:open="addModalOpen" />

    <UModal v-model:open="renameOpen" title="Rename contact">
      <template #body>
        <form @submit.prevent="saveRename">
          <UInput v-model="renameInput" :maxlength="64" placeholder="Display name" class="w-full" autofocus />
        </form>
      </template>
      <template #footer>
        <UFieldGroup class="w-full">
          <UButton label="Save" class="flex-1" block :loading="renameSaving" :disabled="!renameInput.trim()" @click="saveRename" />
          <UButton label="Cancel" variant="outline" class="flex-1" block @click="renameOpen = false" />
        </UFieldGroup>
      </template>
    </UModal>

  </div>
</template>
