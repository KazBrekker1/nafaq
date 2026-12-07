<script setup lang="ts">
import type { ConversationListItem } from "~/composables/useDM";
import { formatRelativeTime, truncateNodeId } from "~/utils/format";

const { conversationList, deleteConversation, clearRequest } = useDM();
const { displayName, isContact, isBlocked, add: addContact, setBlocked } = useContacts();
const toast = useToast();
const now = useNow({ scheduler: (cb) => useIntervalFn(cb, 60_000) });

// A conversation stays a request until its sender is saved as a contact.
const chats = computed(() => conversationList.value.filter(c => !isBlocked(c.peerId) && (!c.isRequest || isContact(c.peerId))));
const requests = computed(() => conversationList.value.filter(c => !isBlocked(c.peerId) && c.isRequest && !isContact(c.peerId)));

const tab = ref<"chats" | "requests">("chats");
const tabs = computed(() => [
  { label: "Chats", value: "chats", badge: unreadIn(chats.value) || undefined },
  { label: "Requests", value: "requests", badge: requests.value.length || undefined },
]);
const visible = computed(() => (tab.value === "chats" ? chats.value : requests.value));

function unreadIn(items: ConversationListItem[]) {
  return items.reduce((sum, item) => sum + item.unreadCount, 0);
}

function preview(item: ConversationListItem): string {
  const msg = item.lastMessage;
  if (!msg) return "";
  if (msg.kind === "text") {
    const prefix = msg.direction === "out" ? "You: " : "";
    const text = prefix + msg.content;
    return text.length > 50 ? text.slice(0, 50) + "…" : text;
  }
  return `[File] ${msg.fileName ?? "file"}`;
}

const busy = ref<string | null>(null);

async function acceptRequest(peerId: string) {
  busy.value = peerId;
  try {
    await addContact({
      node_id: peerId,
      display_name: truncateNodeId(peerId),
      added_at: Date.now(),
      last_seen: Date.now(),
      source: "manual",
    });
    clearRequest(peerId);
    toast.add({ title: "Added to contacts", description: "Rename them from the Contacts page." });
  } catch (e) {
    toast.add({ title: "Could not add contact", description: String(e), color: "error" });
  } finally {
    busy.value = null;
  }
}

async function blockAndDelete(peerId: string) {
  busy.value = peerId;
  try {
    await setBlocked(peerId, true);
    await deleteConversation(peerId);
    toast.add({ title: "Blocked and deleted" });
  } catch (e) {
    toast.add({ title: "Could not block", description: String(e), color: "error" });
  } finally {
    busy.value = null;
  }
}
</script>

<template>
  <div class="min-h-full bg-default pb-4">

    <!-- Header -->
    <div class="sticky top-0 z-10 space-y-3 border-b border-default bg-default px-5 py-4">
      <h1 class="label">MESSAGES</h1>
      <UTabs v-model="tab" :items="tabs" :content="false" size="sm" class="w-full" />
    </div>

    <div class="max-w-xl mx-auto">

      <UEmpty
        v-if="visible.length === 0"
        icon="i-heroicons-chat-bubble-left-right"
        :title="tab === 'chats' ? 'No conversations' : 'No message requests'"
        :description="tab === 'chats'
          ? 'Start a DM from the Contacts page.'
          : 'Messages from people who aren\'t your contacts show up here.'"
        class="m-5 border-0 shadow-none"
      />

      <div v-for="item in visible" :key="item.peerId" class="border-b border-default">
        <NuxtLink
          :to="`/dm/${item.peerId}`"
          class="flex items-center gap-3 px-5 py-4 transition-colors hover:bg-muted"
        >
          <span
            class="h-2 w-2 shrink-0 rounded-full"
            :class="item.unreadCount > 0 ? 'bg-primary' : 'bg-transparent'"
          />
          <div class="min-w-0 flex-1">
            <div class="flex items-center justify-between gap-2">
              <span class="truncate text-sm font-bold text-highlighted">{{ displayName(item.peerId) }}</span>
              <span class="shrink-0 text-[10px] text-dimmed">
                {{ item.lastMessage ? formatRelativeTime(item.lastMessage.timestamp, now.getTime()) : "" }}
              </span>
            </div>
            <div class="mt-1 flex items-center justify-between gap-2">
              <p class="truncate text-xs text-muted">{{ preview(item) }}</p>
              <UBadge
                v-if="item.unreadCount > 0"
                :label="String(item.unreadCount)"
                color="primary"
                variant="solid"
                size="xs"
                class="shrink-0"
              />
            </div>
          </div>
          <UIcon name="i-heroicons-chevron-right" class="shrink-0 text-base text-dimmed" />
        </NuxtLink>

        <!-- Request actions -->
        <div v-if="tab === 'requests'" class="flex gap-2 px-5 pb-4">
          <UButton
            size="xs"
            icon="i-heroicons-user-plus"
            label="Accept as contact"
            :loading="busy === item.peerId"
            :disabled="busy !== null"
            @click="acceptRequest(item.peerId)"
          />
          <UButton
            size="xs"
            color="error"
            variant="subtle"
            icon="i-heroicons-no-symbol"
            label="Block & delete"
            :disabled="busy !== null"
            @click="blockAndDelete(item.peerId)"
          />
        </div>
      </div>

    </div>
  </div>
</template>
