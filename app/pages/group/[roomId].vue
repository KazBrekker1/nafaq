<script setup lang="ts">
import type { GroupMessage } from "~/composables/useGroupDM";
import { dateDayKey, formatDateDivider, formatTime, truncateNodeId } from "~/utils/format";

const GROUP_WINDOW_MS = 3 * 60 * 1000;

const route = useRoute();
const router = useRouter();
const toast = useToast();
const roomId = computed(() => String(route.params.roomId ?? ""));
const isMobileDevice = typeof navigator !== "undefined" && /android|iphone|ipad|ipod/i.test(navigator.userAgent);

const { rooms, messagesByRoom, hasMoreByRoom, loadMessages, loadOlderMessages, sendMessage, addMember, leaveRoom } = useGroupDM();
const { contacts, displayName: contactDisplayName } = useContacts();
const { nodeId } = useNodeRuntime();
const { isWide } = useLayoutBreakpoints();
const { copy } = useClipboard();
const now = useNow({ scheduler: (cb) => useIntervalFn(cb, 60_000) });

const room = computed(() => rooms.value.find(r => r.id === roomId.value) ?? null);
const roomName = computed(() => room.value?.name || "Group");
const messages = computed<GroupMessage[]>(() => messagesByRoom.value[roomId.value] ?? []);

function isOwnMessage(msg: GroupMessage): boolean {
  return Boolean(nodeId.value && msg.senderId === nodeId.value);
}

function senderLabel(msg: GroupMessage): string {
  if (isOwnMessage(msg)) return "YOU";
  return (msg.senderName || contactDisplayName(msg.senderId) || truncateNodeId(msg.senderId)).toUpperCase();
}

function memberLabel(peerId: string, fallbackName?: string | null): string {
  if (nodeId.value && peerId === nodeId.value) return "You";
  return fallbackName || contactDisplayName(peerId);
}

// ── Timeline with date dividers & grouping ───────────────

type GroupTimelineItem =
  | { type: "date"; key: string; label: string }
  | { type: "msg"; key: string; msg: GroupMessage; grouped: boolean };

const timeline = computed<GroupTimelineItem[]>(() => {
  const out: GroupTimelineItem[] = [];
  let lastDay = "";
  let prevMsg: GroupMessage | null = null;
  const nowMs = now.value.getTime();

  for (const msg of messages.value) {
    const day = dateDayKey(msg.timestamp);
    if (day !== lastDay) {
      out.push({ type: "date", key: `date-${day}`, label: formatDateDivider(msg.timestamp, nowMs) });
      lastDay = day;
      prevMsg = null;
    }
    const grouped = Boolean(
      prevMsg
      && prevMsg.senderId === msg.senderId
      && msg.timestamp - prevMsg.timestamp <= GROUP_WINDOW_MS,
    );
    out.push({ type: "msg", key: msg.id, msg, grouped });
    prevMsg = msg;
  }
  return out;
});

const replyPreviewMap = computed(() => {
  const map = new Map<string, string>();
  for (const m of messages.value) {
    const text = m.content.trim().replace(/\s+/g, " ");
    map.set(m.id, text.length > 90 ? `${text.slice(0, 90)}…` : text);
  }
  return map;
});

function findReplyPreview(replyToId: string | null | undefined): string | null {
  if (!replyToId) return null;
  return replyPreviewMap.value.get(replyToId) ?? null;
}

// ── Pagination & Smart Scroll ────────────────────────────

const messagesEl = useTemplateRef<HTMLElement>("messages-el");
const isNearBottom = ref(true);
const showNewMessagesPill = ref(false);
const loadingOlder = ref(false);

function updateNearBottom() {
  const el = messagesEl.value;
  if (!el) return;
  const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
  isNearBottom.value = dist < 100;
  if (isNearBottom.value) showNewMessagesPill.value = false;
}

async function scrollToBottom(force = false) {
  await nextTick();
  const el = messagesEl.value;
  if (!el) return;
  if (force || isNearBottom.value) {
    el.scrollTop = el.scrollHeight;
    showNewMessagesPill.value = false;
  }
}

watch(() => messages.value.length, (nextLen, prevLen) => {
  if (loadingOlder.value) return;
  if (nextLen > (prevLen ?? 0)) {
    const latest = messages.value[nextLen - 1];
    if ((latest && isOwnMessage(latest)) || isNearBottom.value) {
      void scrollToBottom(true);
    } else {
      showNewMessagesPill.value = true;
    }
  }
});

async function handleLoadOlder() {
  if (loadingOlder.value || !hasMoreByRoom.value[roomId.value]) return;
  const el = messagesEl.value;
  const prevHeight = el?.scrollHeight ?? 0;
  const prevTop = el?.scrollTop ?? 0;
  loadingOlder.value = true;
  try {
    await loadOlderMessages(roomId.value);
    await nextTick();
    if (el) el.scrollTop = prevTop + (el.scrollHeight - prevHeight);
  } finally {
    loadingOlder.value = false;
  }
}

// ── Composer & Reply ─────────────────────────────────────

const inputText = ref("");
const sending = ref(false);
const replyTo = ref<GroupMessage | null>(null);

async function send() {
  const text = inputText.value.trim();
  if (!text || sending.value) return;
  const prevReply = replyTo.value;
  const replyId = prevReply?.id;
  inputText.value = "";
  replyTo.value = null;
  sending.value = true;
  try {
    await sendMessage(roomId.value, text, replyId);
  } catch (e) {
    inputText.value = text;
    replyTo.value = prevReply;
    toast.add({ title: "Message not sent", description: String(e), color: "error" });
  } finally {
    sending.value = false;
  }
}

function onComposerKeydown(e: KeyboardEvent) {
  if (e.key === "Enter" && !e.shiftKey && !isMobileDevice && !e.isComposing) {
    e.preventDefault();
    void send();
  }
}

function copyText(msg: GroupMessage) {
  if (!msg.content) return;
  void copy(msg.content);
  toast.add({ title: "Copied message", duration: 1500 });
}

// ── Members modal (view, add member, leave group) ────────

const membersModalOpen = ref(false);
const addingMemberId = ref<string | null>(null);
const leaveConfirmOpen = ref(false);
const leaving = ref(false);

const addableContacts = computed(() => {
  const existing = new Set((room.value?.members ?? []).map(m => m.peerId));
  return contacts.value.filter(c => !c.blocked && !existing.has(c.node_id));
});

async function handleAddMember(peerId: string) {
  addingMemberId.value = peerId;
  try {
    await addMember(roomId.value, peerId);
    toast.add({ title: `Added ${contactDisplayName(peerId)}`, color: "success" });
  } catch (e) {
    toast.add({ title: "Could not add member", description: String(e), color: "error" });
  } finally {
    addingMemberId.value = null;
  }
}

async function handleLeaveGroup() {
  leaving.value = true;
  try {
    await leaveRoom(roomId.value);
    leaveConfirmOpen.value = false;
    membersModalOpen.value = false;
    await navigateTo("/messages");
  } catch (e) {
    toast.add({ title: "Could not leave group", description: String(e), color: "error" });
  } finally {
    leaving.value = false;
  }
}

// ── Navigation & Lifecycle ───────────────────────────────

function goBack() {
  if (import.meta.client && window.history.state?.back) router.back();
  else navigateTo("/messages");
}

const { height: viewportHeight, offsetTop: viewportOffset, keyboardOpen } = useVisualViewport("100%", () => scrollToBottom(true));

watch(roomId, (id) => {
  if (!id) return;
  inputText.value = "";
  replyTo.value = null;
  membersModalOpen.value = false;
  leaveConfirmOpen.value = false;
  isNearBottom.value = true;
  showNewMessagesPill.value = false;
  void loadMessages(id).then(() => scrollToBottom(true));
}, { immediate: true });
</script>

<template>
  <div class="lg:grid lg:h-full lg:grid-cols-[320px_minmax(0,1fr)]">
    <section
      v-if="isWide"
      aria-label="Conversations"
      class="hidden min-h-0 flex-col border-r border-seam bg-default safe-area-top lg:flex"
    >
      <PaneHeader index="03" label="Messages" as="h2" />
      <ConversationList :selected-group="roomId" />
    </section>

    <div
      class="mx-auto flex w-full max-w-3xl min-w-0 flex-col bg-panel safe-area-top safe-area-x md:max-w-none lg:mx-0"
      :class="{ 'safe-area-bottom': !keyboardOpen }"
      :style="{ height: viewportHeight, transform: viewportOffset ? `translateY(${viewportOffset}px)` : undefined }"
    >
      <!-- Header -->
      <header class="sticky top-0 z-10 flex h-[60px] shrink-0 items-center gap-2.5 border-b border-seam bg-panel px-3 lg:gap-3 lg:ps-6 lg:pe-5">
        <UButton icon="i-lucide-chevron-left" color="neutral" aria-label="Back" class="lg:hidden" @click="goBack" />

        <MonoAvatar :name="roomName" size="sm" />
        <div class="min-w-0 flex-1">
          <h1 class="truncate text-[16px] leading-tight font-bold text-highlighted">{{ roomName }}</h1>
          <p class="mt-1 font-mono text-[9.5px] leading-none font-bold tracking-[0.12em] text-muted uppercase">
            {{ room?.members.length ?? 0 }} member{{ (room?.members.length ?? 0) === 1 ? "" : "s" }} · GROUP
          </p>
        </div>

        <UButton
          icon="i-lucide-users"
          label="Members"
          color="neutral"
          class="shrink-0"
          :ui="{ label: 'hidden sm:inline' }"
          @click="membersModalOpen = true"
        />
      </header>

      <!-- Message list -->
      <div class="relative flex min-h-0 flex-1 flex-col bg-default">
        <div ref="messages-el" class="flex-1 overflow-y-auto" @scroll.passive="updateNearBottom">
          <div class="flex items-center gap-2 px-4 pt-2.5 font-mono text-[9px] font-bold tracking-[0.16em] text-dimmed lg:mx-auto lg:max-w-[880px] lg:px-7 lg:pt-3" aria-hidden="true">
            <UIcon name="i-lucide-lock" class="size-[13px]" />
            <span>GROUP · E2E</span>
            <span class="nf-rule" />
          </div>

          <div v-if="hasMoreByRoom[roomId]" class="flex justify-center pt-3">
            <UButton
              size="xs"
              color="neutral"
              label="Load older messages"
              :loading="loadingOlder"
              @click="handleLoadOlder"
            />
          </div>

          <UEmpty
            v-if="timeline.length === 0"
            icon="i-lucide-messages-square"
            title="No messages yet"
            description="Send the first message to the group."
            class="mt-10"
          />

          <div class="px-3.5 py-3 lg:mx-auto lg:max-w-[880px] lg:px-7 lg:pb-4">
            <template v-for="item in timeline" :key="item.key">
              <div v-if="item.type === 'date'" class="my-4 flex items-center gap-2.5 first:mt-1" aria-hidden="true">
                <span class="h-px flex-1 bg-seam-soft" />
                <span class="label text-[9px]">{{ item.label }}</span>
                <span class="h-px flex-1 bg-seam-soft" />
              </div>

              <div
                v-else
                class="group flex flex-col"
                :class="[
                  isOwnMessage(item.msg) ? 'items-end' : 'items-start',
                  item.grouped ? 'mt-1' : 'mt-3.5',
                ]"
              >
                <div
                  v-if="!item.grouped"
                  class="mb-1.5 flex gap-2 font-mono text-[9px] leading-none font-bold tracking-[0.14em] text-dimmed"
                  :class="isOwnMessage(item.msg) ? 'flex-row-reverse' : ''"
                >
                  <span :class="isOwnMessage(item.msg) ? 'text-primary' : ''">
                    {{ senderLabel(item.msg) }}
                  </span>
                  <span>{{ formatTime(item.msg.timestamp) }}</span>
                </div>

                <div
                  class="flex max-w-full items-center gap-1.5"
                  :class="isOwnMessage(item.msg) ? 'flex-row-reverse' : 'flex-row'"
                >
                  <div
                    class="max-w-[82vw] rounded-[4px] px-3 py-2 text-[14px] leading-[1.42] break-words whitespace-pre-wrap select-text md:max-w-[460px] lg:max-w-[520px]"
                    :class="isOwnMessage(item.msg)
                      ? 'rounded-tr-none bg-primary text-inverted'
                      : 'rounded-tl-none border border-seam-soft bg-(--nf-bubble-in) text-default'"
                  >
                    <div
                      v-if="findReplyPreview(item.msg.replyToId)"
                      class="mb-1.5 rounded-[2px] border-l-2 px-2 py-1 text-[11.5px] leading-snug"
                      :class="isOwnMessage(item.msg)
                        ? 'border-white/60 bg-black/20 text-inverted/85'
                        : 'border-primary bg-well/60 text-muted'"
                    >
                      {{ findReplyPreview(item.msg.replyToId) }}
                    </div>
                    <LinkifiedText :text="item.msg.content" :inverted="isOwnMessage(item.msg)" />
                  </div>

                  <div class="flex shrink-0 items-center gap-0.5 opacity-60 transition-opacity group-hover:opacity-100 focus-within:opacity-100 sm:opacity-0">
                    <UButton
                      size="xs"
                      variant="ghost"
                      color="neutral"
                      icon="i-lucide-reply"
                      aria-label="Reply"
                      title="Reply"
                      @click="replyTo = item.msg"
                    />
                    <UButton
                      size="xs"
                      variant="ghost"
                      color="neutral"
                      icon="i-lucide-copy"
                      aria-label="Copy text"
                      title="Copy text"
                      @click="copyText(item.msg)"
                    />
                  </div>
                </div>
              </div>
            </template>
          </div>
        </div>

        <UButton
          v-if="showNewMessagesPill"
          size="xs"
          variant="solid"
          color="primary"
          icon="i-lucide-chevron-down"
          label="New messages"
          class="absolute right-4 bottom-3 z-20 shadow-(--nf-overlay)"
          @click="scrollToBottom(true)"
        />
      </div>

      <!-- Reply bar -->
      <div
        v-if="replyTo"
        class="flex shrink-0 items-center gap-2 border-t border-seam-soft bg-module px-3.5 py-2 lg:px-[max(1rem,calc((100%-880px)/2+1rem))]"
      >
        <UIcon name="i-lucide-reply" class="size-3.5 shrink-0 text-primary" />
        <div class="min-w-0 flex-1">
          <p class="font-mono text-[9px] font-bold tracking-[0.12em] text-primary uppercase">
            Replying to {{ senderLabel(replyTo) }}
          </p>
          <p class="truncate text-[12px] text-muted">{{ replyTo.content }}</p>
        </div>
        <UButton icon="i-lucide-x" size="xs" color="neutral" variant="ghost" aria-label="Cancel reply" @click="replyTo = null" />
      </div>

      <!-- Composer -->
      <form
        class="flex shrink-0 items-end gap-2 border-t border-seam bg-panel px-3 py-2.5 lg:px-[max(1rem,calc((100%-880px)/2+1rem))]"
        @submit.prevent="send"
      >
        <UTextarea
          v-model="inputText"
          :rows="1"
          autoresize
          :maxrows="5"
          :placeholder="`Message ${roomName}…`"
          aria-label="Group message"
          class="min-w-0 flex-1"
          @keydown="onComposerKeydown"
        />
        <UButton
          type="submit"
          icon="i-lucide-send"
          variant="solid"
          class="shrink-0"
          :disabled="!inputText.trim() || sending"
          aria-label="Send"
        />
      </form>
    </div>

    <!-- Members modal -->
    <UModal v-model:open="membersModalOpen" :title="`${roomName} · Members`" :ui="{ content: 'md:max-w-[440px]' }">
      <template #body>
        <div class="space-y-5">
          <div>
            <p class="label mb-2">Current members ({{ room?.members.length ?? 0 }})</p>
            <ul class="divide-y divide-seam-soft rounded-[4px] border border-seam-soft">
              <li
                v-for="m in room?.members ?? []"
                :key="m.peerId"
                class="flex items-center gap-3 px-3 py-2.5"
              >
                <MonoAvatar :name="memberLabel(m.peerId, m.displayName)" size="sm" />
                <div class="min-w-0 flex-1">
                  <p class="truncate text-[13.5px] font-bold text-highlighted">{{ memberLabel(m.peerId, m.displayName) }}</p>
                  <p class="truncate font-mono text-[10px] text-dimmed">{{ truncateNodeId(m.peerId) }}</p>
                </div>
              </li>
            </ul>
          </div>

          <div v-if="addableContacts.length > 0">
            <p class="label mb-2">Add contact</p>
            <ul class="max-h-48 divide-y divide-seam-soft overflow-y-auto rounded-[4px] border border-seam-soft">
              <li
                v-for="c in addableContacts"
                :key="c.node_id"
                class="flex items-center gap-3 px-3 py-2"
              >
                <MonoAvatar :name="c.display_name" size="sm" />
                <span class="min-w-0 flex-1 truncate text-[13.5px] font-bold text-highlighted">{{ c.display_name }}</span>
                <UButton
                  size="xs"
                  color="neutral"
                  icon="i-lucide-user-plus"
                  label="Add"
                  :loading="addingMemberId === c.node_id"
                  :disabled="addingMemberId !== null"
                  @click="handleAddMember(c.node_id)"
                />
              </li>
            </ul>
          </div>
        </div>
      </template>
      <template #footer>
        <div class="flex w-full gap-2">
          <UButton label="Leave group" color="error" icon="i-lucide-x" @click="leaveConfirmOpen = true" />
          <span class="flex-1" />
          <UButton label="Done" color="neutral" @click="membersModalOpen = false" />
        </div>
      </template>
    </UModal>

    <!-- Leave group confirmation -->
    <UModal v-model:open="leaveConfirmOpen" title="Leave group" :ui="{ content: 'md:max-w-[380px]' }">
      <template #body>
        <p class="text-[13px] text-muted">
          Leave <strong class="text-highlighted">{{ roomName }}</strong>? You will no longer receive messages from this group.
        </p>
      </template>
      <template #footer>
        <div class="flex w-full gap-2">
          <UButton label="Cancel" color="neutral" class="flex-1" block @click="leaveConfirmOpen = false" />
          <UButton label="Leave" color="error" variant="solid" class="flex-1" block :loading="leaving" @click="handleLeaveGroup" />
        </div>
      </template>
    </UModal>
  </div>
</template>
