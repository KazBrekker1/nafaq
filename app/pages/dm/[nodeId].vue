<script setup lang="ts">
import { invoke } from "@tauri-apps/api/core";
import type { DmMessage } from "~/composables/useDM";
import { formatTime, truncateNodeId } from "~/utils/format";

const route = useRoute();
const router = useRouter();
const toast = useToast();
const peerId = computed(() => String(route.params.nodeId ?? ""));

const {
  conversations, connectErrors, openConversation, reconnect, clearActiveConversation,
  sendText, retryMessage, sendFile, acceptFileOffer, rejectFileOffer, clearRequest,
} = useDM();
const { add: addContact, isContact: isSavedContact, isBlocked, setBlocked, displayName: resolveDisplayName } = useContacts();
const { isOnline } = usePresence();
const { createCall, error: callError, state: callState, startWaitingForAnswer, terminateCall } = useCall();

const isContact = computed(() => isSavedContact(peerId.value));
const blocked = computed(() => isBlocked(peerId.value));
const contactName = computed(() => resolveDisplayName(peerId.value));
const online = computed(() => isOnline(peerId.value));

async function handleAddContact() {
  try {
    await addContact({
      node_id: peerId.value,
      display_name: truncateNodeId(peerId.value),
      added_at: Date.now(),
      last_seen: Date.now(),
      source: "manual",
    });
    clearRequest(peerId.value);
  } catch (e) {
    toast.add({ title: "Could not add contact", description: String(e), color: "error" });
  }
}

async function handleUnblock() {
  try {
    await setBlocked(peerId.value, false);
  } catch (e) {
    toast.add({ title: "Could not unblock", description: String(e), color: "error" });
  }
}

// ── Messages ──────────────────────────────────────────────

const messages = computed<DmMessage[]>(() => conversations.value[peerId.value] ?? []);

// ── Scroll to bottom ──────────────────────────────────────

const messagesEl = useTemplateRef<HTMLElement>("messages-el");

async function scrollToBottom() {
  await nextTick();
  if (messagesEl.value) {
    messagesEl.value.scrollTop = messagesEl.value.scrollHeight;
  }
}

watch(() => messages.value.length, scrollToBottom);

// ── Text input ────────────────────────────────────────────

const inputText = ref("");
const sending = ref(false);

async function send() {
  const text = inputText.value.trim();
  if (!text || sending.value) return;
  inputText.value = "";
  sending.value = true;
  try {
    // Persisted and shown right away; delivery status follows via events.
    await sendText(peerId.value, text);
  } catch (e) {
    inputText.value = text;
    toast.add({ title: "Message not sent", description: String(e), color: "error" });
  } finally {
    sending.value = false;
  }
}

async function retry(msg: DmMessage) {
  try {
    await retryMessage(msg.id);
  } catch (e) {
    toast.add({ title: "Retry failed", description: String(e), color: "error" });
  }
}

const retryingConnection = ref(false);
async function retryConnection() {
  retryingConnection.value = true;
  try {
    await reconnect(peerId.value);
  } finally {
    retryingConnection.value = false;
  }
}

// ── Files ─────────────────────────────────────────────────

const attaching = ref(false);

async function attachFile() {
  if (attaching.value) return;
  attaching.value = true;
  try {
    await sendFile(peerId.value); // null = picker cancelled
  } catch (e) {
    toast.add({ title: "Could not send file", description: String(e), color: "error" });
  } finally {
    attaching.value = false;
  }
}

async function acceptFile(msg: DmMessage) {
  try {
    await acceptFileOffer(peerId.value, msg.id);
  } catch (e) {
    toast.add({ title: "Could not download file", description: String(e), color: "error" });
  }
}

async function declineFile(msg: DmMessage) {
  try {
    await rejectFileOffer(peerId.value, msg.id);
  } catch (e) {
    toast.add({ title: "Could not decline file", description: String(e), color: "error" });
  }
}

// ── Call escalation ───────────────────────────────────────

const callBusy = computed(() => callState.value !== "idle");

function callFailed(description: string) {
  toast.add({ title: "Call failed", description, color: "error" });
}

async function initiateCall() {
  if (callBusy.value) {
    toast.add({ title: "Already in a call", description: "Finish the current call first.", color: "warning" });
    return;
  }
  const target = peerId.value;
  // Create a call first, then send the ticket via DM.
  const t = await createCall();
  if (!t) {
    callFailed(callError.value || "Call ticket unavailable.");
    return;
  }
  try {
    await invoke("send_dm", {
      peerId: target,
      message: { type: "call_invite", ticket: t },
    });
  } catch (e) {
    // The callee never received the invite — navigating to /call would just
    // wait forever. Tear down the half-created call (terminateCall also
    // closes the backend call session) and surface the failure.
    console.warn("[dm] Call invite delivery failed:", e);
    callError.value = "Could not deliver the call invite. Check the connection and try again.";
    callFailed(callError.value);
    await terminateCall({ navigate: false });
    return;
  }
  startWaitingForAnswer(target);
  navigateTo("/call");
}

// ── Navigation ────────────────────────────────────────────

function goBack() {
  // history.state.back is set by vue-router when there's an in-app page to
  // return to; otherwise (deep link, fresh launch) go to the list.
  if (import.meta.client && window.history.state?.back) router.back();
  else navigateTo("/messages");
}

// ── Keyboard-aware viewport ──────────────────────────────

const { height: viewportHeight, offsetTop: viewportOffset, keyboardOpen } = useVisualViewport("100%", scrollToBottom);

// ── Conversation lifecycle ───────────────────────────────
// The page instance is reused for /dm/A → /dm/B, so everything keys off the
// route param, not onMounted.

watch(peerId, (newId) => {
  if (!newId) return;
  // Runs when the param changes (/dm/A → /dm/B) and when the page unmounts.
  onWatcherCleanup(() => clearActiveConversation(newId));
  inputText.value = "";
  void openConversation(newId).then(scrollToBottom);
  void scrollToBottom();
  // "Call" buttons elsewhere link here with ?call=1 — start the call once and
  // drop the query so a reload/back doesn't dial again.
  if (route.query.call) {
    void router.replace({ query: {} });
    void initiateCall();
  }
}, { immediate: true });
</script>

<template>
  <div
    class="flex flex-col bg-default safe-area-top safe-area-x"
    :class="{ 'safe-area-bottom': !keyboardOpen }"
    :style="{ height: viewportHeight, transform: viewportOffset ? `translateY(${viewportOffset}px)` : undefined }"
  >

    <!-- Header -->
    <div class="sticky top-0 z-10 flex shrink-0 items-center gap-3 border-b-2 border-(--ui-border-accented) bg-default px-4 py-3">
      <UButton
        icon="i-heroicons-arrow-left"
        variant="ghost"
        color="neutral"
        size="sm"
        aria-label="Back"
        @click="goBack"
      />

      <!-- Name + online status -->
      <div class="flex min-w-0 flex-1 items-center gap-2">
        <span class="truncate text-sm font-bold text-highlighted">{{ contactName }}</span>
        <span
          class="inline-block h-2 w-2 shrink-0 rounded-full"
          :class="online ? 'bg-success' : 'bg-accented'"
          :title="online ? 'online' : 'offline'"
        />
        <span class="hidden shrink-0 text-[10px] text-dimmed sm:inline">{{ online ? "online" : "offline" }}</span>
      </div>

      <UButton
        v-if="!isContact && !blocked"
        icon="i-heroicons-user-plus"
        label="ADD"
        variant="subtle"
        color="primary"
        size="xs"
        class="shrink-0"
        @click="handleAddContact"
      />

      <UButton
        icon="i-heroicons-phone"
        label="CALL"
        variant="subtle"
        color="neutral"
        size="xs"
        class="shrink-0"
        :loading="callState === 'creating'"
        :disabled="callBusy || blocked"
        @click="initiateCall"
      />
    </div>

    <!-- Blocked / request / unreachable banners -->
    <div
      v-if="blocked"
      class="flex shrink-0 items-center justify-between gap-3 border-b-2 border-(--ui-border-accented) bg-elevated px-5 py-2 text-[10px] tracking-widest text-error"
    >
      <span>YOU BLOCKED THIS PERSON</span>
      <UButton size="xs" variant="link" label="UNBLOCK" @click="handleUnblock" />
    </div>
    <div
      v-if="!blocked && !isContact && messages.length > 0"
      class="shrink-0 border-b-2 border-(--ui-border-accented) bg-elevated px-5 py-2 text-[10px] tracking-widest text-dimmed"
    >
      NOT IN YOUR CONTACTS · CALLS AND FILES FROM THEM ARE BLOCKED UNTIL YOU ADD THEM
    </div>
    <div
      v-if="!blocked && connectErrors[peerId]"
      class="flex shrink-0 items-center justify-between gap-3 border-b-2 border-(--ui-border-accented) bg-elevated px-5 py-2 text-[10px] tracking-widest text-dimmed"
    >
      <span>CAN'T REACH PEER · MESSAGES ARE QUEUED</span>
      <UButton
        size="xs"
        variant="link"
        label="RETRY"
        :loading="retryingConnection"
        @click="retryConnection"
      />
    </div>

    <!-- Message list -->
    <div ref="messages-el" class="flex-1 overflow-y-auto px-5 py-5 space-y-5">

      <UEmpty
        v-if="messages.length === 0"
        icon="i-heroicons-chat-bubble-left-right"
        title="No messages yet"
        description="Say hello!"
        class="h-full justify-center border-0 shadow-none"
      />

      <div
        v-for="msg in messages"
        :key="msg.id"
        class="flex flex-col"
        :class="msg.direction === 'out' ? 'items-end' : 'items-start'"
      >
        <!-- Sender label + time -->
        <div
          class="mb-1 flex items-center gap-2"
          :class="msg.direction === 'out' ? 'flex-row-reverse' : ''"
        >
          <span class="text-[9px] font-bold tracking-widest" :class="msg.direction === 'out' ? 'text-primary' : 'text-dimmed'">
            {{ msg.direction === "out" ? "YOU" : contactName.toUpperCase() }}
          </span>
          <span class="text-[9px] text-dimmed">{{ formatTime(msg.timestamp) }}</span>
        </div>

        <!-- Text message -->
        <template v-if="msg.kind === 'text'">
          <div
            class="select-text break-words max-w-[80%] border-2 px-3 py-2 text-xs whitespace-pre-wrap"
            :class="msg.direction === 'out'
              ? 'border-(--ui-border-accented) bg-primary text-inverted'
              : 'border-(--ui-border-accented) bg-elevated text-highlighted'"
          >
            {{ msg.content }}
          </div>
          <template v-if="msg.direction === 'out'">
            <button
              v-if="msg.status === 'failed' || msg.status === 'queued'"
              class="mt-1 flex items-center gap-1 text-[9px] tracking-widest hover:underline"
              :class="msg.status === 'failed' ? 'text-error' : 'text-warning'"
              :title="msg.failReason || 'Tap to retry'"
              @click="retry(msg)"
            >
              <UIcon name="i-heroicons-arrow-path" />
              {{ msg.status === "failed" ? "FAILED" : "QUEUED" }} · RETRY
            </button>
            <div v-else class="mt-1 text-[9px] tracking-widest text-dimmed">
              <template v-if="msg.status === 'sending'">SENDING…</template>
              <template v-else-if="msg.status === 'delivered'">✓✓ DELIVERED</template>
              <template v-else-if="msg.status === 'sent'">✓ SENT</template>
            </div>
          </template>
        </template>

        <!-- File message -->
        <FileMessage
          v-else
          :message="msg"
          @accept="acceptFile(msg)"
          @decline="declineFile(msg)"
        />
      </div>

    </div>

    <!-- Input bar -->
    <form
      v-if="!blocked"
      class="flex shrink-0 items-center gap-2 border-t-2 border-(--ui-border-accented) bg-default px-4 py-3"
      @submit.prevent="send"
    >
      <UButton
        icon="i-heroicons-paper-clip"
        variant="ghost"
        color="neutral"
        size="sm"
        :loading="attaching"
        title="Attach file"
        aria-label="Attach file"
        @click="attachFile"
      />

      <UInput
        v-model="inputText"
        placeholder="Type a message..."
        class="flex-1"
        enterkeyhint="send"
      />

      <UButton
        type="submit"
        icon="i-heroicons-paper-airplane"
        variant="solid"
        color="primary"
        size="sm"
        class="shrink-0"
        :disabled="!inputText.trim()"
        aria-label="Send"
      />
    </form>

  </div>
</template>
