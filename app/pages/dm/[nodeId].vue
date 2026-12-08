<script setup lang="ts">
import { invoke } from "@tauri-apps/api/core";
import type { DmMessage } from "~/composables/useDM";
import { formatTime, relayHost, truncateNodeId } from "~/utils/format";

const route = useRoute();
const router = useRouter();
const toast = useToast();
const peerId = computed(() => String(route.params.nodeId ?? ""));

const {
  conversations, connectErrors, openConversation, reconnect, clearActiveConversation,
  sendText, retryMessage, sendFile, acceptFileOffer, rejectFileOffer, clearRequest,
} = useDM();
const {
  add: addContact, setRelay: setContactRelay, find: findContact, isContact: isSavedContact, isBlocked, setBlocked, displayName: resolveDisplayName,
} = useContacts();
const { parseContactAddress } = useRelayConfig();
const { isOnline } = usePresence();
const { createCall, error: callError, state: callState, startWaitingForAnswer, terminateCall } = useCall();
const { isWide } = useLayoutBreakpoints();

const isContact = computed(() => isSavedContact(peerId.value));
const blocked = computed(() => isBlocked(peerId.value));
const contactName = computed(() => resolveDisplayName(peerId.value));
const online = computed(() => isOnline(peerId.value));
const shortPeerId = computed(() => truncateNodeId(peerId.value).replace("...", "…").toUpperCase());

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

// ── Reachability hint ─────────────────────────────────────
// Only after a send or call to a contact actually failed: they may have
// changed relays while you were both apart. Strangers' relays are never used.
const callUnreachable = ref(false);
const unreachable = computed(() => isContact.value && !blocked.value && (
  callUnreachable.value
  || !!connectErrors.value[peerId.value]
  || messages.value.some(m => m.direction === "out" && m.status === "failed")
));
const contactRelayHost = computed(() => {
  const url = findContact(peerId.value)?.relay_url;
  return url ? relayHost(url) : "the Nafaq relay";
});

const relayScannerOpen = ref(false);
async function updateRelayFromQr(scanned: string) {
  const contact = findContact(peerId.value);
  if (!contact) return;
  try {
    const { nodeId, relayUrl } = await parseContactAddress(scanned);
    if (nodeId !== contact.node_id) {
      toast.add({ title: "Different person", description: `That address isn't ${contact.display_name}'s.`, color: "error" });
      return;
    }
    await setContactRelay(contact.node_id, relayUrl);
    callUnreachable.value = false;
    toast.add({
      title: `Updated ${contact.display_name}'s relay`,
      description: relayUrl ? relayHost(relayUrl) : "Nafaq relay (default)",
      color: "success",
    });
    void reconnect(contact.node_id);
  } catch (e) {
    toast.add({ title: "Couldn't update relay", description: String(e), color: "error" });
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
    callUnreachable.value = true;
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
  callUnreachable.value = false;
  void openConversation(newId).then(scrollToBottom);
  void scrollToBottom();
  // "Call" buttons elsewhere link here with ?call=1 — start the call once and
  // drop the query so a reload/back doesn't dial again.
  if (route.query.call) {
    void router.replace({ query: {} });
    void initiateCall();
  }
}, { immediate: true });

// Messages that landed here while backgrounded are already read; back in the
// foreground, drop their Android notification too.
useEventListener(document, "visibilitychange", () => {
  if (!document.hidden) androidBridge()?.cancelMessageNotification(peerId.value);
});
</script>

<template>
  <!-- Phones and md: the chat alone, full screen, with a back key. From lg:
       the conversation list column (this chat selected) beside it. -->
  <div class="lg:grid lg:h-full lg:grid-cols-[320px_minmax(0,1fr)]">
    <section
      v-if="isWide"
      aria-label="Conversations"
      class="hidden min-h-0 flex-col border-r border-seam bg-default safe-area-top lg:flex"
    >
      <PaneHeader index="03" label="Messages" as="h2" />
      <ConversationList :selected="peerId" />
    </section>

    <div
      class="mx-auto flex w-full max-w-3xl min-w-0 flex-col bg-panel safe-area-top safe-area-x md:max-w-none lg:mx-0"
      :class="{ 'safe-area-bottom': !keyboardOpen }"
      :style="{ height: viewportHeight, transform: viewportOffset ? `translateY(${viewportOffset}px)` : undefined }"
    >

      <!-- Header: back, who, call within thumb reach -->
      <header class="sticky top-0 z-10 flex h-[60px] shrink-0 items-center gap-2.5 border-b border-seam bg-panel px-3 lg:gap-3 lg:ps-6 lg:pe-5">
        <UButton icon="i-lucide-chevron-left" color="neutral" aria-label="Back" class="lg:hidden" @click="goBack" />

        <MonoAvatar :name="contactName" size="sm" :led="online ? 'success' : 'off'" />
        <div class="min-w-0 flex-1">
          <h1 class="truncate text-[16px] leading-tight font-bold text-highlighted">{{ contactName }}</h1>
          <p class="mt-1 flex items-center gap-1.5 font-mono text-[9.5px] leading-none font-bold tracking-[0.12em] text-muted">
            <span :class="online ? 'text-success' : ''">{{ online ? "ONLINE" : "OFFLINE" }}</span>
            <span class="text-dimmed" aria-hidden="true">·</span>
            <span class="truncate text-dimmed">{{ shortPeerId }}</span>
          </p>
        </div>

        <UButton
          v-if="!isContact && !blocked"
          icon="i-lucide-user-plus"
          label="Add"
          color="primary"
          aria-label="Add to contacts"
          class="shrink-0"
          :ui="{ label: 'hidden sm:inline' }"
          @click="handleAddContact"
        />

        <UButton
          icon="i-lucide-phone"
          label="Call"
          variant="solid"
          class="shrink-0"
          :loading="callState === 'creating'"
          :disabled="callBusy || blocked"
          @click="initiateCall"
        />
      </header>

      <!-- Blocked / request / unreachable strips -->
      <div
        v-if="blocked"
        class="flex min-h-[44px] shrink-0 items-center gap-2.5 border-b border-seam bg-panel px-4 py-1.5 font-mono text-[10px] font-bold tracking-[0.14em] text-error"
        role="status"
      >
        <StatusLed color="error" />
        <span class="flex-1">YOU BLOCKED THIS PERSON</span>
        <UButton size="xs" color="neutral" label="Unblock" @click="handleUnblock" />
      </div>
      <div
        v-if="!blocked && !isContact && messages.length > 0"
        class="flex shrink-0 items-start gap-2.5 border-b border-seam bg-panel px-4 py-2.5 font-mono text-[10px] leading-relaxed font-bold tracking-[0.12em] text-muted"
      >
        <StatusLed color="hollow" class="mt-[5px]" />
        <span>NOT IN YOUR CONTACTS · CALLS AND FILES FROM THEM ARE BLOCKED UNTIL YOU ADD THEM</span>
      </div>
      <div
        v-if="unreachable"
        class="shrink-0 border-b border-seam bg-panel px-4 py-2.5"
        role="status"
      >
        <p class="flex items-center gap-2 font-mono text-[10px] font-bold tracking-[0.14em] text-warning">
          <StatusLed color="warning" />
          <span class="truncate uppercase">Couldn't reach {{ contactName }} via {{ contactRelayHost }}</span>
        </p>
        <p class="mt-1 text-[12px] text-muted">
          Messages stay queued while they're offline. If they changed relays while you were both apart, scan their new address QR.
        </p>
        <div class="mt-2 flex gap-2">
          <UButton size="xs" color="neutral" label="Retry" :loading="retryingConnection" @click="retryConnection" />
          <UButton size="xs" color="neutral" icon="i-lucide-qr-code" label="Update via QR" @click="relayScannerOpen = true" />
        </div>
      </div>
      <div
        v-else-if="!blocked && connectErrors[peerId]"
        class="flex min-h-[44px] shrink-0 items-center gap-2.5 border-b border-seam bg-panel px-4 py-1.5 font-mono text-[10px] font-bold tracking-[0.14em] text-warning"
        role="status"
      >
        <StatusLed color="warning" blink />
        <span class="flex-1">CAN'T REACH PEER · MESSAGES ARE QUEUED</span>
        <UButton size="xs" color="neutral" label="Retry" :loading="retryingConnection" @click="retryConnection" />
      </div>

      <!-- Message list -->
      <div ref="messages-el" class="flex-1 overflow-y-auto bg-default">
        <!-- TODO(path): show DIRECT / RELAYED here once the backend reports the
             connection path per peer. -->
        <div class="flex items-center gap-2 px-4 pt-2.5 font-mono text-[9px] font-bold tracking-[0.16em] text-dimmed lg:mx-auto lg:max-w-[880px] lg:px-7 lg:pt-3" aria-hidden="true">
          <UIcon name="i-lucide-lock" class="size-[13px]" />
          <span>E2E</span>
          <span class="nf-rule" />
        </div>

        <UEmpty
          v-if="messages.length === 0"
          icon="i-lucide-messages-square"
          title="No messages yet"
          description="Say hello!"
          class="mt-10"
        />

        <!-- Readable column on wide screens: bubbles and composer stay within
             880px instead of drifting to opposite edges of a full screen. -->
        <div class="space-y-3.5 px-3.5 py-3 lg:mx-auto lg:max-w-[880px] lg:px-7 lg:pb-4">
          <div
            v-for="msg in messages"
            :key="msg.id"
            class="flex flex-col"
            :class="msg.direction === 'out' ? 'items-end' : 'items-start'"
          >
            <!-- Sender label + time -->
            <div
              class="mb-1.5 flex gap-2 font-mono text-[9px] leading-none font-bold tracking-[0.14em] text-dimmed"
              :class="msg.direction === 'out' ? 'flex-row-reverse' : ''"
            >
              <span :class="msg.direction === 'out' ? 'text-primary' : ''">
                {{ msg.direction === "out" ? "YOU" : contactName.toUpperCase() }}
              </span>
              <span>{{ formatTime(msg.timestamp) }}</span>
            </div>

            <!-- Text message -->
            <template v-if="msg.kind === 'text'">
              <div
                class="max-w-[82%] rounded-[4px] px-3 py-2 text-[14px] leading-[1.42] break-words whitespace-pre-wrap select-text md:max-w-[62%] lg:max-w-[min(62%,520px)]"
                :class="msg.direction === 'out'
                  ? 'rounded-tr-none bg-primary text-inverted'
                  : 'rounded-tl-none border border-seam-soft bg-(--nf-bubble-in) text-default'"
              >
                {{ msg.content }}
              </div>
              <template v-if="msg.direction === 'out'">
                <UButton
                  v-if="msg.status === 'failed' || msg.status === 'queued'"
                  variant="link"
                  :color="msg.status === 'failed' ? 'error' : 'warning'"
                  icon="i-lucide-refresh-cw"
                  class="mt-1 min-h-[32px] text-[9px] tracking-[0.14em]"
                  :title="msg.failReason || 'Tap to retry'"
                  :label="`${msg.status === 'failed' ? 'Failed' : 'Queued'} · retry`"
                  :ui="{ leadingIcon: 'size-3' }"
                  @click="retry(msg)"
                />
                <div v-else class="mt-1.5 font-mono text-[9px] font-bold tracking-[0.14em] text-dimmed">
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
      </div>

      <!-- Composer -->
      <form
        v-if="!blocked"
        class="flex shrink-0 items-center gap-2 border-t border-seam bg-panel px-3 py-2.5 lg:px-[max(1rem,calc((100%-880px)/2+1rem))]"
        @submit.prevent="send"
      >
        <UButton
          icon="i-lucide-paperclip"
          color="neutral"
          :loading="attaching"
          title="Attach file"
          aria-label="Attach file"
          @click="attachFile"
        />

        <UInput
          v-model="inputText"
          :placeholder="`Message ${contactName}…`"
          aria-label="Message"
          class="min-w-0 flex-1"
          enterkeyhint="send"
        />

        <UButton
          type="submit"
          icon="i-lucide-send"
          variant="solid"
          class="shrink-0"
          :disabled="!inputText.trim()"
          aria-label="Send"
        />
      </form>

    </div>
    <QrScanner v-model:open="relayScannerOpen" @scan="updateRelayFromQr" />
  </div>
</template>
