<script setup lang="ts">
// Invite saved contacts into the ongoing call over DM, without leaving /call
// (navigating away from /call hangs up).
import { avatarLetter } from "~/utils/format";

const open = defineModel<boolean>("open", { required: true });

const { peers, inviteToCall } = useCall();
const { contacts } = useContacts();
const { isOnline } = usePresence();

const query = ref("");
const status = ref<Record<string, "sending" | "sent" | "failed">>({});
const errors = ref<Record<string, string>>({});

watch(open, (isOpen) => {
  if (isOpen) {
    query.value = "";
    status.value = {};
    errors.value = {};
  }
});

const candidates = computed(() => {
  const q = query.value.trim().toLowerCase();
  return contacts.value
    .filter(c => !c.blocked && !peers.value.includes(c.node_id))
    .filter(c => !q || c.display_name.toLowerCase().includes(q) || c.node_id.startsWith(q))
    .sort((a, b) => Number(isOnline(b.node_id)) - Number(isOnline(a.node_id)));
});

async function invite(nodeId: string) {
  if (status.value[nodeId] === "sending") return;
  status.value[nodeId] = "sending";
  delete errors.value[nodeId];
  try {
    await inviteToCall(nodeId);
    status.value[nodeId] = "sent";
  } catch (e) {
    status.value[nodeId] = "failed";
    errors.value[nodeId] = String(e);
  }
}
</script>

<template>
  <UModal v-model:open="open" title="Invite to call" description="They'll get a ringing call invite.">
    <template #body>
      <div class="space-y-3">
        <UInput v-model="query" icon="i-heroicons-magnifying-glass" placeholder="Search contacts" class="w-full" />

        <UEmpty
          v-if="candidates.length === 0"
          icon="i-heroicons-user-group"
          :description="contacts.length === 0 ? 'No saved contacts yet.' : 'Everyone you could invite is already here.'"
        />

        <div v-else class="max-h-[50vh] divide-y divide-default overflow-y-auto border-2 border-default">
          <div v-for="contact in candidates" :key="contact.node_id" class="flex items-center gap-3 px-3 py-2">
            <UChip :color="isOnline(contact.node_id) ? 'success' : 'neutral'" position="bottom-right" inset>
              <UAvatar :text="avatarLetter(contact.display_name)" size="sm" />
            </UChip>
            <div class="min-w-0 flex-1">
              <p class="truncate text-xs font-bold text-highlighted">{{ contact.display_name }}</p>
              <p v-if="errors[contact.node_id]" class="truncate text-[10px] text-error">{{ errors[contact.node_id] }}</p>
              <p v-else class="text-[10px] text-dimmed">{{ isOnline(contact.node_id) ? "online" : "offline" }}</p>
            </div>
            <UButton
              size="xs"
              :color="status[contact.node_id] === 'sent' ? 'success' : status[contact.node_id] === 'failed' ? 'error' : 'primary'"
              :variant="status[contact.node_id] === 'sent' ? 'subtle' : 'solid'"
              :icon="status[contact.node_id] === 'sent' ? 'i-heroicons-check' : 'i-heroicons-phone-arrow-up-right'"
              :loading="status[contact.node_id] === 'sending'"
              :disabled="status[contact.node_id] === 'sent'"
              :label="status[contact.node_id] === 'sent' ? 'Invited' : status[contact.node_id] === 'failed' ? 'Retry' : 'Invite'"
              @click="invite(contact.node_id)"
            />
          </div>
        </div>
      </div>
    </template>
    <template #footer>
      <UButton label="Done" variant="outline" block @click="open = false" />
    </template>
  </UModal>
</template>
