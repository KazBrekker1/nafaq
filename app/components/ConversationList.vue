<script setup lang="ts">
import type { ConversationListItem } from "~/composables/useDM";
import { formatRelativeTime } from "~/utils/format";

// The Messages list: Chats / Requests segmented control, day-grouped rows
// and request actions. Rendered by /messages (phones and desktop) and, from
// lg, as the list column beside an open chat on /dm/[nodeId]. Rows link to
// /dm/<id>; `selected` highlights the open one.
const { selected = null } = defineProps<{
  /** Peer whose chat is open beside the list. */
  selected?: string | null;
}>();

const { conversationList } = useDM();
const { displayName, isContact, isBlocked } = useContacts();
const { isOnline } = usePresence();
const { requests, busy, acceptRequest, blockAndDelete } = useMessageRequests();
const now = useNow({ scheduler: (cb) => useIntervalFn(cb, 60_000) });
const { isWide } = useLayoutBreakpoints();

// A conversation stays a request until its sender is saved as a contact.
const chats = computed(() => conversationList.value.filter(c => !isBlocked(c.peerId) && (!c.isRequest || isContact(c.peerId))));

const tab = ref<"chats" | "requests">("chats");
const tabs = computed(() => [
  { label: "Chats", value: "chats", count: unreadIn(chats.value) },
  { label: "Requests", value: "requests", count: requests.value.length },
]);
const visible = computed(() => (tab.value === "chats" ? chats.value : requests.value));

// Show the tab the open chat lives in: on opening it, once the lists load,
// and when an accepted request moves over to Chats. A tab the user picks by
// hand is left alone.
const selectedIsRequest = computed(() => !!selected && requests.value.some(r => r.peerId === selected));
watch([() => selected, selectedIsRequest], ([peerId, isRequest]) => {
  if (!peerId) return;
  if (isRequest) tab.value = "requests";
  else if (chats.value.some(c => c.peerId === peerId)) tab.value = "chats";
}, { immediate: true });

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

function rowClass(peerId: string) {
  if (peerId === selected) return "bg-(--nf-row-selected) shadow-[inset_3px_0_0_var(--ui-color-primary-400)]";
  return tab.value === "requests" ? "bg-primary/5 shadow-[inset_2px_0_0_var(--ui-primary)]" : "";
}

// From lg the rows scroll inside the list column, which remounts when moving
// between /messages and /dm: keep its scroll position across that.
const scroller = useTemplateRef<HTMLElement>("scroller");
const savedScroll = useState("nf-conversations-scroll", () => 0);
onMounted(() => {
  if (scroller.value) scroller.value.scrollTop = savedScroll.value;
});
useEventListener(scroller, "scroll", () => {
  if (scroller.value) savedScroll.value = scroller.value.scrollTop;
}, { passive: true });
</script>

<template>
  <div class="lg:flex lg:min-h-0 lg:flex-1 lg:flex-col">
    <div class="px-4 pt-3.5 pb-1 lg:shrink-0 lg:px-3.5 lg:pt-3">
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

    <div ref="scroller" class="lg:min-h-0 lg:flex-1 lg:overflow-y-auto lg:pb-4">
      <!-- From lg the empty pane beside the list carries the standby mark:
           one per screen, so the list keeps a plain icon there. -->
      <UEmpty
        v-if="visible.length === 0"
        :icon="isWide ? 'i-lucide-messages-square' : undefined"
        :title="tab === 'chats' ? 'No conversations' : 'No message requests'"
        :description="tab === 'chats'
          ? 'Start a DM from the Contacts page.'
          : 'Messages from people who aren\'t your contacts show up here.'"
        class="mx-4 mt-4 rounded-md border border-dashed border-seam py-8"
      >
        <template v-if="!isWide" #leading>
          <NafaqMark state="empty" :size="64" decorative />
        </template>
      </UEmpty>

      <section v-for="group in groups" :key="group.label" :aria-label="group.label">
        <div class="flex items-center gap-2 px-4 pt-3.5 pb-1.5" aria-hidden="true">
          <span class="label text-[9px]">{{ group.label }}</span>
          <span class="h-px flex-1 bg-seam-soft" />
        </div>

        <ul class="divide-y divide-seam-soft border-y border-seam-soft">
          <li v-for="item in group.items" :key="item.peerId" :class="rowClass(item.peerId)">
            <NuxtLink
              :to="`/dm/${item.peerId}`"
              class="flex min-h-[68px] items-center gap-3 px-4 py-3 transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary"
              :class="item.peerId === selected ? '' : 'hover:bg-elevated/50 md:hover:bg-(--nf-row-hover)'"
              :aria-current="item.peerId === selected ? 'page' : undefined"
            >
              <MonoAvatar
                :name="displayName(item.peerId)"
                :request="tab === 'requests'"
                :led="tab === 'requests' ? undefined : (isOnline(item.peerId) ? 'success' : 'off')"
              />
              <div class="min-w-0 flex-1">
                <div class="flex items-baseline justify-between gap-2">
                  <span
                    class="truncate text-[15px] font-bold"
                    :class="[
                      item.peerId === selected ? 'text-primary dark:text-(--ui-color-primary-200)' : 'text-highlighted',
                      { 'font-mono text-[13px] tracking-[0.04em]': tab === 'requests' },
                    ]"
                  >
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
  </div>
</template>
