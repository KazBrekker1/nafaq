<script setup lang="ts">
import type { ConversationListItem } from "~/composables/useDM";
import { formatRelativeTime } from "~/utils/format";

const { conversationList } = useDM();
const { displayName, isContact, isBlocked } = useContacts();
const { isOnline } = usePresence();
const { requests, busy, acceptRequest, blockAndDelete } = useMessageRequests();
const now = useNow({ scheduler: (cb) => useIntervalFn(cb, 60_000) });

// A conversation stays a request until its sender is saved as a contact.
const chats = computed(() => conversationList.value.filter(c => !isBlocked(c.peerId) && (!c.isRequest || isContact(c.peerId))));

const tab = ref<"chats" | "requests">("chats");
const tabs = computed(() => [
  { label: "Chats", value: "chats", count: unreadIn(chats.value) },
  { label: "Requests", value: "requests", count: requests.value.length },
]);
const visible = computed(() => (tab.value === "chats" ? chats.value : requests.value));

function unreadIn(items: ConversationListItem[]) {
  return items.reduce((sum, item) => sum + item.unreadCount, 0);
}

// Day separators: today first, then everything older.
const groups = computed(() => {
  const midnight = new Date(now.value);
  midnight.setHours(0, 0, 0, 0);
  const today: ConversationListItem[] = [];
  const earlier: ConversationListItem[] = [];
  for (const item of visible.value) {
    ((item.lastMessage?.timestamp ?? 0) >= midnight.getTime() ? today : earlier).push(item);
  }
  return [
    { label: "Today", items: today },
    { label: "Earlier", items: earlier },
  ].filter(group => group.items.length > 0);
});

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

// Outgoing messages still waiting on the durable outbox.
function pendingLabel(item: ConversationListItem): string | null {
  const msg = item.lastMessage;
  if (!msg || msg.direction !== "out") return null;
  if (msg.status === "queued") return "Queued";
  if (msg.status === "failed") return "Failed";
  return null;
}
</script>

<template>
  <div class="mx-auto min-h-full max-w-2xl bg-default pb-6 md:border-x md:border-seam">

    <div class="px-4 pt-3.5 pb-1">
      <UTabs v-model="tab" :items="tabs" :content="false" class="w-full" aria-label="Conversations">
        <template #leading="{ item }">
          <StatusLed :color="item.value === tab ? 'primary' : 'off'" size="sm" />
        </template>
        <template #trailing="{ item }">
          <CountChip
            v-if="item.count > 0"
            :value="item.count"
            :label="item.value === 'chats' ? `${item.count} unread` : `${item.count} requests`"
            class="h-[14px] min-w-[18px] text-[9px]"
          />
        </template>
      </UTabs>
    </div>

    <UEmpty
      v-if="visible.length === 0"
      icon="i-lucide-messages-square"
      :title="tab === 'chats' ? 'No conversations' : 'No message requests'"
      :description="tab === 'chats'
        ? 'Start a DM from the Contacts page.'
        : 'Messages from people who aren\'t your contacts show up here.'"
      class="mx-4 mt-4 rounded-md border border-dashed border-seam py-8"
    />

    <section v-for="group in groups" :key="group.label" :aria-label="group.label">
      <div class="flex items-center gap-2 px-4 pt-3.5 pb-1.5" aria-hidden="true">
        <span class="label text-[9px]">{{ group.label }}</span>
        <span class="h-px flex-1 bg-seam-soft" />
      </div>

      <ul class="divide-y divide-seam-soft border-y border-seam-soft">
        <li v-for="item in group.items" :key="item.peerId" :class="{ 'bg-primary/5 shadow-[inset_2px_0_0_var(--ui-primary)]': tab === 'requests' }">
          <NuxtLink
            :to="`/dm/${item.peerId}`"
            class="flex min-h-[68px] items-center gap-3 px-4 py-3 transition-colors hover:bg-elevated/50 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary"
          >
            <MonoAvatar
              :name="displayName(item.peerId)"
              :request="tab === 'requests'"
              :led="tab === 'requests' ? undefined : (isOnline(item.peerId) ? 'success' : 'off')"
            />
            <div class="min-w-0 flex-1">
              <div class="flex items-baseline justify-between gap-2">
                <span class="truncate text-[15px] font-bold text-highlighted" :class="{ 'font-mono text-[13px] tracking-[0.04em]': tab === 'requests' }">
                  {{ displayName(item.peerId) }}
                </span>
                <span class="shrink-0 font-mono text-[10px] font-semibold uppercase tracking-[0.06em] text-dimmed">
                  {{ item.lastMessage ? formatRelativeTime(item.lastMessage.timestamp, now.getTime()) : "" }}
                </span>
              </div>
              <div class="mt-1 flex items-center justify-between gap-2">
                <p class="truncate text-[13px]" :class="item.unreadCount > 0 ? 'text-default' : 'text-muted'">{{ preview(item) }}</p>
                <CountChip v-if="item.unreadCount > 0" :value="item.unreadCount" :label="`${item.unreadCount} unread`" />
                <span
                  v-else-if="pendingLabel(item)"
                  class="shrink-0 font-mono text-[9px] font-bold uppercase tracking-[0.14em]"
                  :class="pendingLabel(item) === 'Failed' ? 'text-error' : 'text-warning'"
                >{{ pendingLabel(item) }}</span>
              </div>
            </div>
          </NuxtLink>

          <!-- Request actions -->
          <div v-if="tab === 'requests'" class="flex gap-2 px-4 pb-3 ps-[68px]">
            <UButton
              size="sm"
              variant="solid"
              icon="i-lucide-user-plus"
              label="Accept"
              :loading="busy === item.peerId"
              :disabled="busy !== null"
              @click="acceptRequest(item.peerId)"
            />
            <UButton
              size="sm"
              color="error"
              icon="i-lucide-ban"
              label="Block & delete"
              :disabled="busy !== null"
              @click="blockAndDelete(item.peerId)"
            />
          </div>
        </li>
      </ul>
    </section>

  </div>
</template>
