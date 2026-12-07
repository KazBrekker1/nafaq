<script setup lang="ts">
// Invite saved contacts into the ongoing call over DM, without leaving /call
// (navigating away from /call hangs up).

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
        <UInput v-model="query" icon="i-lucide-search" placeholder="Search contacts" aria-label="Search contacts" class="w-full" />

        <UEmpty
          v-if="candidates.length === 0"
          icon="i-lucide-users"
          :description="contacts.length === 0 ? 'No saved contacts yet.' : 'Everyone you could invite is already here.'"
        />

        <div v-else class="max-h-[50vh] divide-y divide-seam-soft overflow-y-auto rounded-md border border-seam">
          <div v-for="contact in candidates" :key="contact.node_id" class="flex min-h-[60px] items-center gap-3 px-3 py-2.5">
            <MonoAvatar :name="contact.display_name" size="sm" :led="isOnline(contact.node_id) ? 'success' : 'off'" />
            <div class="min-w-0 flex-1">
              <p class="truncate text-[14px] font-bold text-highlighted">{{ contact.display_name }}</p>
              <p v-if="errors[contact.node_id]" class="truncate text-[12px] text-error">{{ errors[contact.node_id] }}</p>
              <p v-else class="font-mono text-[10px] font-semibold tracking-[0.1em] uppercase" :class="isOnline(contact.node_id) ? 'text-success' : 'text-dimmed'">
                {{ isOnline(contact.node_id) ? "Online" : "Offline" }}
              </p>
            </div>
            <UButton
              size="sm"
              :color="status[contact.node_id] === 'sent' ? 'success' : status[contact.node_id] === 'failed' ? 'error' : 'primary'"
              :variant="status[contact.node_id] === 'sent' ? 'subtle' : 'solid'"
              :icon="status[contact.node_id] === 'sent' ? 'i-lucide-check' : 'i-lucide-phone'"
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
      <UButton label="Done" color="neutral" block @click="open = false" />
    </template>
  </UModal>
</template>
