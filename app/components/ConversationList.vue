<script setup lang="ts">
import type { ConversationListItem } from "~/composables/useDM";
import type { GroupRoomSummary } from "~/composables/useGroupDM";
import { formatRelativeTime } from "~/utils/format";

// The Messages list: search bar, Chats / Groups / Requests tabs, day-grouped rows,
// request actions, and "+ New group" modal. Rendered by /messages and, from lg,
// as the list column beside an open chat (/dm/[nodeId] or /group/[roomId]).
const { selected = null, selectedGroup = null } = defineProps<{
  /** Peer whose DM is open beside the list. */
  selected?: string | null;
  /** Group room open beside the list. */
  selectedGroup?: string | null;
}>();

const { conversationList } = useDM();
const { rooms, createRoom } = useGroupDM();
const { contacts, displayName, isContact, isBlocked } = useContacts();
const { isOnline } = usePresence();
const { nodeId } = useNodeRuntime();
const { requests, busy, acceptRequest, blockAndDelete } = useMessageRequests();
const now = useNow({ scheduler: (cb) => useIntervalFn(cb, 60_000) });
const { isWide } = useLayoutBreakpoints();
const toast = useToast();

const searchQuery = ref("");
const normalizedQuery = computed(() => searchQuery.value.trim().toLowerCase());

function matchesDm(item: ConversationListItem): boolean {
  const q = normalizedQuery.value;
  if (!q) return true;
  const name = displayName(item.peerId).toLowerCase();
  const content = (item.lastMessage?.content ?? "").toLowerCase();
  return name.includes(q) || item.peerId.toLowerCase().includes(q) || content.includes(q);
}

function matchesGroup(room: GroupRoomSummary): boolean {
  const q = normalizedQuery.value;
  if (!q) return true;
  return room.name.toLowerCase().includes(q) || (room.lastMessage?.content ?? "").toLowerCase().includes(q);
}

// A conversation stays a request until its sender is saved as a contact.
const allChats = computed(() =>
  conversationList.value.filter(c => !isBlocked(c.peerId) && (!c.isRequest || isContact(c.peerId))),
);
const chats = computed(() => allChats.value.filter(matchesDm));
const filteredRequests = computed(() => requests.value.filter(matchesDm));
const filteredGroups = computed(() => rooms.value.filter(matchesGroup));

const tab = ref<"chats" | "groups" | "requests">("chats");
const tabs = computed(() => [
  { label: "Chats", value: "chats", count: unreadIn(allChats.value) },
  { label: "Groups", value: "groups", count: rooms.value.length },
  { label: "Requests", value: "requests", count: requests.value.length },
]);
const visible = computed(() => (tab.value === "chats" ? chats.value : filteredRequests.value));

const selectedIsRequest = computed(() => !!selected && requests.value.some(r => r.peerId === selected));
watch([() => selected, () => selectedGroup, selectedIsRequest], ([peerId, roomId, isRequest]) => {
  if (roomId) {
    tab.value = "groups";
    return;
  }
  if (!peerId) return;
  if (isRequest) tab.value = "requests";
  else if (allChats.value.some(c => c.peerId === peerId)) tab.value = "chats";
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
  if (msg.kind === "voice") return "[Voice note]";
  return `[File] ${msg.fileName ?? "file"}`;
}

function groupPreview(room: GroupRoomSummary): string {
  const msg = room.lastMessage;
  if (!msg) return `${room.members.length} member${room.members.length === 1 ? "" : "s"}`;
  const sender = nodeId.value && msg.senderId === nodeId.value
    ? "You"
    : (msg.senderName || displayName(msg.senderId));
  const text = `${sender}: ${msg.content}`;
  return text.length > 50 ? text.slice(0, 50) + "…" : text;
}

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

// ── New group modal ───────────────────────────────────────

const newGroupOpen = ref(false);
const newGroupName = ref("");
const selectedMembers = ref<string[]>([]);
const creatingGroup = ref(false);
const selectableContacts = computed(() => contacts.value.filter(c => !c.blocked));

function toggleMember(peerId: string) {
  if (selectedMembers.value.includes(peerId)) {
    selectedMembers.value = selectedMembers.value.filter(id => id !== peerId);
  } else {
    selectedMembers.value = [...selectedMembers.value, peerId];
  }
}

function openNewGroupModal() {
  newGroupName.value = "";
  selectedMembers.value = [];
  newGroupOpen.value = true;
}

async function submitNewGroup() {
  const name = newGroupName.value.trim();
  if (!name || creatingGroup.value) return;
  creatingGroup.value = true;
  try {
    const room = await createRoom(name, selectedMembers.value);
    newGroupOpen.value = false;
    tab.value = "groups";
    await navigateTo(`/group/${room.id}`);
  } catch (e) {
    toast.add({ title: "Could not create group", description: String(e), color: "error" });
  } finally {
    creatingGroup.value = false;
  }
}

// Scroll persistence across /messages ↔ /dm navigation.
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
    <!-- Search + New group -->
    <div class="flex items-center gap-2 px-4 pt-3 lg:shrink-0 lg:px-3.5">
      <UInput
        v-model="searchQuery"
        icon="i-lucide-search"
        placeholder="Search messages…"
        aria-label="Search messages"
        size="sm"
        class="min-w-0 flex-1"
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
      <UButton
        size="sm"
        color="neutral"
        icon="i-lucide-plus"
        aria-label="New group"
        title="New group"
        @click="openNewGroupModal"
      />
    </div>

    <div class="px-4 pt-2.5 pb-1 lg:shrink-0 lg:px-3.5">
      <UTabs v-model="tab" :items="tabs" :content="false" class="w-full" aria-label="Conversations">
        <template #leading="{ item }">
          <StatusLed :color="item.value === tab ? 'primary' : 'off'" size="sm" />
        </template>
        <template #trailing="{ item }">
          <CountChip
            v-if="item.count > 0"
            :value="item.count"
            :label="item.value === 'chats' ? `${item.count} unread` : `${item.count} ${item.value}`"
            class="h-[14px] min-w-[18px] text-[9px]"
          />
        </template>
      </UTabs>
    </div>

    <div ref="scroller" class="lg:min-h-0 lg:flex-1 lg:overflow-y-auto lg:pb-4">
      <!-- Groups tab -->
      <template v-if="tab === 'groups'">
        <UEmpty
          v-if="filteredGroups.length === 0"
          :icon="isWide ? 'i-lucide-users' : undefined"
          :title="searchQuery.trim() ? 'No matching groups' : 'No groups yet'"
          :description="searchQuery.trim() ? 'Try another search term.' : 'Create a group to chat with multiple contacts.'"
          class="mx-4 mt-4 rounded-md border border-dashed border-seam py-8"
        >
          <template v-if="!isWide" #leading>
            <NafaqMark state="empty" :size="64" decorative />
          </template>
          <template v-if="rooms.length === 0 && !searchQuery.trim()" #actions>
            <UButton
              size="sm"
              variant="solid"
              icon="i-lucide-plus"
              label="New group"
              block
              @click="openNewGroupModal"
            />
          </template>
        </UEmpty>

        <ul v-else class="mt-2 divide-y divide-seam-soft border-y border-seam-soft">
          <li
            v-for="room in filteredGroups"
            :key="room.id"
            :class="room.id === selectedGroup ? 'bg-(--nf-row-selected) shadow-[inset_3px_0_0_var(--ui-color-primary-400)]' : ''"
          >
            <NuxtLink
              :to="`/group/${room.id}`"
              class="flex min-h-[68px] items-center gap-3 px-4 py-3 transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary"
              :class="room.id === selectedGroup ? '' : 'hover:bg-elevated/50 md:hover:bg-(--nf-row-hover)'"
              :aria-current="room.id === selectedGroup ? 'page' : undefined"
            >
              <MonoAvatar :name="room.name" />
              <div class="min-w-0 flex-1">
                <div class="flex items-baseline justify-between gap-2">
                  <span
                    class="truncate text-[15px] font-bold"
                    :class="room.id === selectedGroup ? 'text-primary dark:text-(--ui-color-primary-200)' : 'text-highlighted'"
                  >
                    {{ room.name }}
                  </span>
                  <span class="shrink-0 font-mono text-[10px] font-semibold uppercase tracking-[0.06em] text-dimmed">
                    {{ formatRelativeTime(room.lastMessage?.timestamp ?? room.updatedAt, now.getTime()) }}
                  </span>
                </div>
                <div class="mt-1 flex items-center justify-between gap-2">
                  <p class="truncate text-[13px] text-muted">{{ groupPreview(room) }}</p>
                  <span class="shrink-0 font-mono text-[9px] font-bold tracking-[0.1em] text-dimmed uppercase">
                    {{ room.members.length }}
                  </span>
                </div>
              </div>
            </NuxtLink>
          </li>
        </ul>
      </template>

      <!-- Chats / Requests tabs -->
      <template v-else>
        <UEmpty
          v-if="visible.length === 0"
          :icon="isWide ? 'i-lucide-messages-square' : undefined"
          :title="searchQuery.trim()
            ? 'No matching conversations'
            : (tab === 'chats' ? 'No conversations' : 'No message requests')"
          :description="searchQuery.trim()
            ? 'Try another search term.'
            : (tab === 'chats'
              ? 'Start a DM from the Contacts page.'
              : 'Messages from people who aren\'t your contacts show up here.')"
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
      </template>
    </div>

    <!-- New group modal -->
    <UModal v-model:open="newGroupOpen" title="New group" :ui="{ content: 'md:max-w-[420px]' }">
      <template #body>
        <form class="space-y-4" @submit.prevent="submitNewGroup">
          <div>
            <p class="label mb-1.5">Group name</p>
            <UInput v-model="newGroupName" :maxlength="64" placeholder="e.g. Weekend crew" class="w-full" autofocus />
          </div>
          <div>
            <p class="label mb-1.5">Members ({{ selectedMembers.length }} selected)</p>
            <p v-if="selectableContacts.length === 0" class="text-[12px] text-muted">
              No saved contacts yet. You can still create the group and add members later.
            </p>
            <ul v-else class="max-h-56 divide-y divide-seam-soft overflow-y-auto rounded-[4px] border border-seam-soft">
              <li v-for="c in selectableContacts" :key="c.node_id">
                <button
                  type="button"
                  class="flex w-full items-center gap-3 px-3 py-2.5 text-left transition-colors hover:bg-(--nf-row-hover)"
                  :aria-pressed="selectedMembers.includes(c.node_id)"
                  @click="toggleMember(c.node_id)"
                >
                  <StatusLed :color="selectedMembers.includes(c.node_id) ? 'primary' : 'off'" />
                  <MonoAvatar :name="c.display_name" size="sm" />
                  <span class="min-w-0 flex-1 truncate text-[13.5px] font-bold text-highlighted">{{ c.display_name }}</span>
                  <UIcon v-if="selectedMembers.includes(c.node_id)" name="i-lucide-check" class="size-4 text-primary" />
                </button>
              </li>
            </ul>
          </div>
        </form>
      </template>
      <template #footer>
        <div class="flex w-full gap-2">
          <UButton label="Cancel" color="neutral" class="flex-1" block @click="newGroupOpen = false" />
          <UButton
            label="Create group"
            variant="solid"
            class="flex-1"
            block
            :loading="creatingGroup"
            :disabled="!newGroupName.trim()"
            @click="submitNewGroup"
          />
        </div>
      </template>
    </UModal>
  </div>
</template>
