<script setup lang="ts">
import type { DropdownMenuItem } from "@nuxt/ui";
import { invoke } from "@tauri-apps/api/core";
import type { CallHistoryEntry, DmMessage, StoredDmMessage } from "~/composables/useDM";
import {
  dateDayKey,
  formatCallDuration,
  formatDateDivider,
  formatTime,
  formatVoiceDuration,
  relayHost,
  truncateNodeId,
} from "~/utils/format";

const GROUP_WINDOW_MS = 3 * 60 * 1000;

const route = useRoute();
const router = useRouter();
const toast = useToast();
const peerId = computed(() => String(route.params.nodeId ?? ""));
const isMobileDevice = typeof navigator !== "undefined" && /android|iphone|ipad|ipod/i.test(navigator.userAgent);

const {
  conversations, hasMore, connectErrors, openConversation, loadOlderMessages, reconnect,
  clearActiveConversation, sendText, deleteMessage, searchMessages, retryMessage,
  sendFile, sendFileObject, acceptFileOffer, rejectFileOffer,
  cancelFileDownload, cancelFileOffer, retryFileOffer,
  sendVoiceNote, listCallHistory, deleteConversation,
} = useDM();
const {
  setRelay: setContactRelay, find: findContact, isContact: isSavedContact,
  isBlocked, setBlocked, displayName: resolveDisplayName,
} = useContacts();
const { acceptRequest } = useMessageRequests();
const { parseContactAddress } = useRelayConfig();
const { isOnline } = usePresence();
const { createCall, error: callError, state: callState, startWaitingForAnswer, terminateCall } = useCall();
const media = useMedia();
const { isWide } = useLayoutBreakpoints();
const { copy } = useClipboard();
const now = useNow({ scheduler: (cb) => useIntervalFn(cb, 60_000) });

const isContact = computed(() => isSavedContact(peerId.value));
const blocked = computed(() => isBlocked(peerId.value));
const contactName = computed(() => resolveDisplayName(peerId.value));
const shortPeerId = computed(() => truncateNodeId(peerId.value).replace("...", "…").toUpperCase());

interface PeerConnectionPath {
  peerId: string;
  transport: "direct" | "relay" | "none";
  rttMs: number | null;
  scope: "call" | "dm" | null;
}

const connectionPath = ref<PeerConnectionPath>({
  peerId: "",
  transport: "none",
  rttMs: null,
  scope: null,
});

const online = computed(() => isOnline(peerId.value) || connectionPath.value.transport !== "none");

async function refreshConnectionPath(targetId = peerId.value) {
  if (!targetId) {
    connectionPath.value = { peerId: "", transport: "none", rttMs: null, scope: null };
    return;
  }
  try {
    const info = await invoke<PeerConnectionPath>("get_peer_connection_path", { peerId: targetId });
    if (peerId.value === targetId) {
      connectionPath.value = info;
    }
  } catch {
    if (peerId.value === targetId) {
      connectionPath.value = { peerId: targetId, transport: "none", rttMs: null, scope: null };
    }
  }
}

useIntervalFn(() => {
  void refreshConnectionPath();
}, 3000);

async function handleAddContact() {
  await acceptRequest(peerId.value);
}

async function handleUnblock() {
  try {
    await setBlocked(peerId.value, false);
  } catch (e) {
    toast.add({ title: "Could not unblock", description: String(e), color: "error" });
  }
}

// ── Messages & Call History Timeline ─────────────────────

const messages = computed<DmMessage[]>(() => conversations.value[peerId.value] ?? []);
const callHistory = ref<CallHistoryEntry[]>([]);

async function loadHistory(id: string) {
  const entries = await listCallHistory(id, 100);
  if (peerId.value === id) {
    callHistory.value = entries;
  }
}

type TimelineItem =
  | { type: "date"; key: string; label: string }
  | { type: "call"; key: string; entry: CallHistoryEntry }
  | { type: "msg"; key: string; msg: DmMessage; grouped: boolean };

const timeline = computed<TimelineItem[]>(() => {
  const combined: Array<
    | { kind: "msg"; ts: number; msg: DmMessage }
    | { kind: "call"; ts: number; entry: CallHistoryEntry }
  > = [
    ...messages.value.map(msg => ({ kind: "msg" as const, ts: msg.timestamp, msg })),
    ...callHistory.value.map(entry => ({ kind: "call" as const, ts: entry.timestamp, entry })),
  ];
  combined.sort((a, b) => a.ts - b.ts);

  const out: TimelineItem[] = [];
  let lastDay = "";
  let prevMsg: DmMessage | null = null;
  const nowMs = now.value.getTime();

  for (const item of combined) {
    const day = dateDayKey(item.ts);
    if (day !== lastDay) {
      out.push({ type: "date", key: `date-${day}`, label: formatDateDivider(item.ts, nowMs) });
      lastDay = day;
      prevMsg = null;
    }
    if (item.kind === "call") {
      out.push({ type: "call", key: `call-${item.entry.id}`, entry: item.entry });
      prevMsg = null;
    } else {
      const grouped = Boolean(
        prevMsg
        && prevMsg.direction === item.msg.direction
        && item.msg.timestamp - prevMsg.timestamp <= GROUP_WINDOW_MS,
      );
      out.push({ type: "msg", key: item.msg.id, msg: item.msg, grouped });
      prevMsg = item.msg;
    }
  }
  return out;
});

function callEventLabel(entry: CallHistoryEntry): string {
  const mediaKind = entry.video ? "video" : "voice";
  switch (entry.status) {
    case "missed":
      return entry.direction === "in" ? `Missed ${mediaKind} call` : `Unanswered ${mediaKind} call`;
    case "declined":
      return `Declined ${mediaKind} call`;
    case "cancelled":
      return `Cancelled ${mediaKind} call`;
    case "answered": {
      const prefix = entry.video ? "Video call" : "Voice call";
      return entry.durationSecs > 0 ? `${prefix} · ${formatCallDuration(entry.durationSecs)}` : prefix;
    }
  }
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
    if (latest?.direction === "out" || isNearBottom.value) {
      void scrollToBottom(true);
    } else {
      showNewMessagesPill.value = true;
    }
  }
});

async function handleLoadOlder() {
  if (loadingOlder.value || !hasMore.value[peerId.value]) return;
  const el = messagesEl.value;
  const prevHeight = el?.scrollHeight ?? 0;
  const prevTop = el?.scrollTop ?? 0;
  loadingOlder.value = true;
  try {
    await loadOlderMessages(peerId.value);
    await nextTick();
    if (el) {
      el.scrollTop = prevTop + (el.scrollHeight - prevHeight);
    }
  } finally {
    loadingOlder.value = false;
  }
}

// ── In-conversation search ───────────────────────────────

const searchOpen = ref(false);
const searchQuery = ref("");
const searchResults = ref<StoredDmMessage[]>([]);
const searching = ref(false);
const searchInputEl = useTemplateRef<HTMLElement>("search-input");

function toggleSearch() {
  searchOpen.value = !searchOpen.value;
  if (!searchOpen.value) {
    searchQuery.value = "";
    searchResults.value = [];
  } else {
    void nextTick(() => {
      const input = searchInputEl.value?.querySelector?.("input");
      input?.focus();
    });
  }
}

let searchSeq = 0;
watch(searchQuery, async (q) => {
  const seq = ++searchSeq;
  if (!q.trim()) {
    searchResults.value = [];
    searching.value = false;
    return;
  }
  searching.value = true;
  try {
    const rows = await searchMessages(q, peerId.value, 50);
    if (seq === searchSeq) searchResults.value = rows;
  } finally {
    if (seq === searchSeq) searching.value = false;
  }
});

function jumpToMessage(messageId: string) {
  const target = messagesEl.value?.querySelector(`[data-msg-id="${CSS.escape(messageId)}"]`);
  if (target) {
    target.scrollIntoView({ behavior: "smooth", block: "center" });
    searchOpen.value = false;
  } else {
    toast.add({
      title: "Message is in older history — load older messages to jump to it.",
      duration: 3500,
    });
  }
}

useEventListener(window, "keydown", (e: KeyboardEvent) => {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "f") {
    e.preventDefault();
    if (!searchOpen.value) toggleSearch();
    else searchInputEl.value?.querySelector?.("input")?.focus();
  } else if (e.key === "Escape" && searchOpen.value) {
    toggleSearch();
  }
});

// ── Reply & Message actions ──────────────────────────────

const replyTo = ref<DmMessage | null>(null);

function startReply(msg: DmMessage) {
  replyTo.value = msg;
}

function replyPreviewText(msg: DmMessage): string {
  if (msg.kind === "file") return `[File] ${msg.fileName || "file"}`;
  if (msg.kind === "voice") return "[Voice note]";
  const t = msg.content.trim().replace(/\s+/g, " ");
  return t.length > 100 ? `${t.slice(0, 100)}…` : t;
}

async function handleDeleteMessage(msg: DmMessage) {
  try {
    await deleteMessage(peerId.value, msg.id);
  } catch (e) {
    toast.add({ title: "Could not delete message", description: String(e), color: "error" });
  }
}

function handleCopyMessage(msg: DmMessage) {
  if (msg.kind === "text" && msg.content) {
    void copy(msg.content);
    toast.add({ title: "Copied message", duration: 1500 });
  }
}

// ── Text input ────────────────────────────────────────────

const inputText = ref("");
const sending = ref(false);

async function send() {
  const text = inputText.value.trim();
  if (!text || sending.value) return;
  const prevReply = replyTo.value;
  const reply = prevReply
    ? { replyToId: prevReply.id, replyPreview: replyPreviewText(prevReply) }
    : undefined;
  inputText.value = "";
  replyTo.value = null;
  sending.value = true;
  try {
    await sendText(peerId.value, text, reply);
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
// Only show if the *latest* outgoing message failed (not a historical one).
const callUnreachable = ref(false);
const latestOutgoingFailed = computed(() => {
  for (let i = messages.value.length - 1; i >= 0; i--) {
    const m = messages.value[i]!;
    if (m.direction === "out") return m.status === "failed";
  }
  return false;
});
const unreachable = computed(() => isContact.value && !blocked.value && (
  callUnreachable.value
  || !!connectErrors.value[peerId.value]
  || latestOutgoingFailed.value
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

// ── Files (picker, drag-drop, clipboard paste, cancel/retry) ─

const attaching = ref(false);
const draggingOver = ref(false);

async function attachFile() {
  if (attaching.value) return;
  attaching.value = true;
  try {
    await sendFile(peerId.value);
  } catch (e) {
    toast.add({ title: "Could not send file", description: String(e), color: "error" });
  } finally {
    attaching.value = false;
  }
}

async function sendDroppedOrPastedFiles(files: FileList | File[]) {
  if (blocked.value || attaching.value) return;
  const list = Array.from(files);
  if (list.length === 0) return;
  attaching.value = true;
  try {
    for (const file of list) {
      await sendFileObject(peerId.value, file);
    }
  } catch (e) {
    toast.add({ title: "Could not send file", description: String(e), color: "error" });
  } finally {
    attaching.value = false;
  }
}

function onDragOver(e: DragEvent) {
  if (blocked.value) return;
  if (e.dataTransfer?.types?.includes("Files")) {
    e.preventDefault();
    draggingOver.value = true;
  }
}

function onDragLeave(e: DragEvent) {
  if (e.currentTarget === e.target) draggingOver.value = false;
}

function onDrop(e: DragEvent) {
  e.preventDefault();
  draggingOver.value = false;
  if (e.dataTransfer?.files?.length) {
    void sendDroppedOrPastedFiles(e.dataTransfer.files);
  }
}

function onPaste(e: ClipboardEvent) {
  if (blocked.value) return;
  const items = e.clipboardData?.items;
  if (!items) return;
  const imageFiles: File[] = [];
  for (const item of Array.from(items)) {
    if (item.kind === "file" && item.type.startsWith("image/")) {
      const f = item.getAsFile();
      if (f) {
        const ext = f.type.split("/")[1] || "png";
        const named = f.name ? f : new File([f], `pasted-${Date.now()}.${ext}`, { type: f.type });
        imageFiles.push(named);
      }
    }
  }
  if (imageFiles.length > 0) {
    e.preventDefault();
    void sendDroppedOrPastedFiles(imageFiles);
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

async function handleCancelDownload(msg: DmMessage) {
  try {
    await cancelFileDownload(peerId.value, msg.id);
  } catch (e) {
    toast.add({ title: "Could not cancel download", description: String(e), color: "error" });
  }
}

async function handleCancelOffer(msg: DmMessage) {
  try {
    await cancelFileOffer(peerId.value, msg.id);
  } catch (e) {
    toast.add({ title: "Could not cancel transfer", description: String(e), color: "error" });
  }
}

async function handleRetryOffer(msg: DmMessage) {
  try {
    await retryFileOffer(peerId.value, msg.id);
  } catch (e) {
    toast.add({ title: "Could not resend file", description: String(e), color: "error" });
  }
}

// ── Voice note recording ──────────────────────────────────

const recording = ref(false);
const recordingMs = ref(0);
const sendingVoice = ref(false);
let mediaRecorder: MediaRecorder | null = null;
let recordStream: MediaStream | null = null;
let recordChunks: Blob[] = [];
let recordStartedAt = 0;
let recordCancelled = false;
let recordToken = 0;
let unmounted = false;
const { resume: startRecordTimer, pause: stopRecordTimer } = useIntervalFn(() => {
  recordingMs.value = Date.now() - recordStartedAt;
}, 200, { immediate: false });

function blobToBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(reader.error ?? new Error("Could not read recording"));
    reader.onload = () => {
      const url = String(reader.result ?? "");
      resolve(url.slice(url.indexOf(",") + 1));
    };
    reader.readAsDataURL(blob);
  });
}

function stopRecordTracks() {
  recordStream?.getTracks().forEach(t => t.stop());
  recordStream = null;
  mediaRecorder = null;
  stopRecordTimer();
  recording.value = false;
}

async function startVoiceRecording() {
  if (recording.value || sendingVoice.value || blocked.value) return;
  if (typeof MediaRecorder === "undefined" || !navigator.mediaDevices?.getUserMedia) {
    toast.add({ title: "Voice recording unavailable on this device", color: "error" });
    return;
  }
  const targetPeerId = peerId.value;
  const token = ++recordToken;
  try {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    if (unmounted || token !== recordToken || peerId.value !== targetPeerId) {
      stream.getTracks().forEach(t => t.stop());
      return;
    }
    recordStream = stream;
    recordChunks = [];
    recordCancelled = false;
    const mimeType = MediaRecorder.isTypeSupported("audio/webm;codecs=opus")
      ? "audio/webm;codecs=opus"
      : MediaRecorder.isTypeSupported("audio/webm")
        ? "audio/webm"
        : "";
    const recorder = mimeType ? new MediaRecorder(stream, { mimeType }) : new MediaRecorder(stream);
    mediaRecorder = recorder;
    recorder.ondataavailable = (ev) => {
      if (ev.data.size > 0) recordChunks.push(ev.data);
    };
    recorder.onstop = async () => {
      const durationMs = Math.max(200, Date.now() - recordStartedAt);
      const chunks = recordChunks.splice(0);
      const mime = recorder.mimeType || chunks[0]?.type || "audio/webm";
      stopRecordTracks();
      if (recordCancelled || chunks.length === 0) return;
      sendingVoice.value = true;
      try {
        const blob = new Blob(chunks, { type: mime });
        const audioBase64 = await blobToBase64(blob);
        await sendVoiceNote(targetPeerId, audioBase64, mime, durationMs);
      } catch (e) {
        toast.add({ title: "Could not send voice note", description: String(e), color: "error" });
      } finally {
        sendingVoice.value = false;
      }
    };
    recordStartedAt = Date.now();
    recordingMs.value = 0;
    recording.value = true;
    startRecordTimer();
    recorder.start();
  } catch (e) {
    if (unmounted || token !== recordToken) return;
    stopRecordTracks();
    toast.add({ title: "Microphone unavailable", description: String(e), color: "error" });
  }
}

function stopVoiceRecording(cancel = false) {
  if (cancel) recordToken++;
  recordCancelled = cancel;
  if (mediaRecorder && mediaRecorder.state !== "inactive") {
    mediaRecorder.stop();
  } else {
    stopRecordTracks();
  }
}

onUnmounted(() => {
  unmounted = true;
  stopVoiceRecording(true);
});

// ── Header menu & Delete conversation ────────────────────

const deleteConvModalOpen = ref(false);
const deletingConv = ref(false);

async function confirmDeleteConversation() {
  deletingConv.value = true;
  try {
    await deleteConversation(peerId.value);
    deleteConvModalOpen.value = false;
    navigateTo("/messages");
  } catch (e) {
    toast.add({ title: "Could not delete conversation", description: String(e), color: "error" });
  } finally {
    deletingConv.value = false;
  }
}

const headerMenuItems = computed<DropdownMenuItem[]>(() => [
  { label: "Search messages", icon: "i-lucide-search", onSelect: () => toggleSearch() },
  {
    label: "Delete conversation",
    icon: "i-lucide-trash-2",
    color: "error",
    onSelect: () => { deleteConvModalOpen.value = true; },
  },
]);

// ── Call escalation ───────────────────────────────────────

const callBusy = computed(() => callState.value !== "idle");
const creatingKind = ref<"audio" | "video" | null>(null);

function callFailed(description: string) {
  toast.add({ title: "Call failed", description, color: "error" });
}

async function initiateCall({ video = true }: { video?: boolean } = {}) {
  if (blocked.value) {
    callFailed("Unblock this contact before calling.");
    return;
  }
  if (callBusy.value) {
    toast.add({ title: "Already in a call", description: "Finish the current call first.", color: "warning" });
    return;
  }
  const target = peerId.value;
  creatingKind.value = video ? "video" : "audio";
  try {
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
      console.warn("[dm] Call invite delivery failed:", e);
      callError.value = "Could not deliver the call invite. Check the connection and try again.";
      callUnreachable.value = true;
      callFailed(callError.value);
      await terminateCall({ navigate: false });
      return;
    }
    if (!video) media.setVideoMuted(true);
    startWaitingForAnswer(target, { video });
    navigateTo(video ? "/call" : "/call?audio=1");
  } finally {
    creatingKind.value = null;
  }
}

// ── Navigation ────────────────────────────────────────────

function goBack() {
  if (import.meta.client && window.history.state?.back) router.back();
  else navigateTo("/messages");
}

// ── Keyboard-aware viewport ──────────────────────────────

const { height: viewportHeight, offsetTop: viewportOffset, keyboardOpen } = useVisualViewport("100%", () => scrollToBottom(true));

// ── Conversation lifecycle ───────────────────────────────

watch(peerId, (newId) => {
  stopVoiceRecording(true);
  callHistory.value = [];
  if (!newId) return;
  onWatcherCleanup(() => clearActiveConversation(newId));
  inputText.value = "";
  replyTo.value = null;
  searchOpen.value = false;
  searchQuery.value = "";
  searchResults.value = [];
  callUnreachable.value = false;
  isNearBottom.value = true;
  showNewMessagesPill.value = false;
  void openConversation(newId).then(() => {
    void scrollToBottom(true);
    void refreshConnectionPath(newId);
  });
  void loadHistory(newId);
  void refreshConnectionPath(newId);
  void scrollToBottom(true);
  if (route.query.call) {
    const audioOnly = route.query.audio === "1" || route.query.audio === "true";
    void router.replace({ query: {} });
    void initiateCall({ video: !audioOnly });
  }
}, { immediate: true });

useEventListener(document, "visibilitychange", () => {
  if (!document.hidden) androidBridge()?.cancelMessageNotification(peerId.value);
});
</script>

<template>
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
      class="relative mx-auto flex w-full max-w-3xl min-w-0 flex-col bg-panel safe-area-top safe-area-x md:max-w-none lg:mx-0"
      :class="{ 'safe-area-bottom': !keyboardOpen }"
      :style="{ height: viewportHeight, transform: viewportOffset ? `translateY(${viewportOffset}px)` : undefined }"
      @dragover="onDragOver"
      @dragleave="onDragLeave"
      @drop="onDrop"
      @paste="onPaste"
    >
      <!-- Drag-and-drop overlay -->
      <div
        v-if="draggingOver"
        class="pointer-events-none absolute inset-2 z-30 flex flex-col items-center justify-center gap-2 rounded-[6px] border-2 border-dashed border-primary bg-panel/90"
      >
        <UIcon name="i-lucide-paperclip" class="size-7 text-primary" />
        <p class="label text-primary">Drop file to send to {{ contactName }}</p>
      </div>

      <!-- Header -->
      <header class="sticky top-0 z-10 flex h-[60px] shrink-0 items-center gap-2 border-b border-seam bg-panel px-3 lg:gap-2.5 lg:ps-6 lg:pe-5">
        <UButton icon="i-lucide-chevron-left" color="neutral" aria-label="Back" class="lg:hidden" @click="goBack" />

        <MonoAvatar :name="contactName" size="sm" :led="online ? 'success' : 'off'" />
        <div class="min-w-0 flex-1">
          <h1 class="truncate text-[16px] leading-tight font-bold text-highlighted">{{ contactName }}</h1>
          <p class="mt-1 flex items-center gap-1.5 font-mono text-[9.5px] leading-none font-bold tracking-[0.12em] text-muted">
            <span :class="online ? 'text-success' : ''">{{ online ? "ONLINE" : "OFFLINE" }}</span>
            <ConnectionPathBadge
              :transport="connectionPath.transport"
              :rtt-ms="connectionPath.rttMs"
              variant="inline"
            />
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
          color="neutral"
          class="shrink-0"
          aria-label="Voice call"
          title="Voice call"
          :loading="callState === 'creating' && creatingKind === 'audio'"
          :disabled="callBusy || blocked"
          @click="initiateCall({ video: false })"
        />

        <UButton
          icon="i-lucide-video"
          label="Video"
          variant="solid"
          class="shrink-0"
          aria-label="Video call"
          title="Video call"
          :ui="{ label: 'hidden sm:inline' }"
          :loading="callState === 'creating' && creatingKind === 'video'"
          :disabled="callBusy || blocked"
          @click="initiateCall({ video: true })"
        />

        <UDropdownMenu :items="headerMenuItems" :content="{ align: 'end' }">
          <UButton icon="i-lucide-ellipsis" color="neutral" aria-label="Conversation options" class="shrink-0" />
        </UDropdownMenu>
      </header>

      <!-- In-conversation search bar -->
      <div v-if="searchOpen" ref="search-input" class="shrink-0 border-b border-seam bg-panel px-3 py-2 lg:px-6">
        <div class="flex items-center gap-2">
          <UInput
            v-model="searchQuery"
            icon="i-lucide-search"
            placeholder="Search in conversation…"
            aria-label="Search in conversation"
            size="sm"
            class="min-w-0 flex-1"
          />
          <UButton icon="i-lucide-x" size="sm" color="neutral" aria-label="Close search" @click="toggleSearch" />
        </div>
        <div v-if="searchQuery.trim()" class="mt-2 max-h-48 overflow-y-auto rounded-[4px] border border-seam-soft bg-default">
          <p v-if="searching" class="px-3 py-2 font-mono text-[10px] text-dimmed uppercase">Searching…</p>
          <p v-else-if="searchResults.length === 0" class="px-3 py-2 text-[12px] text-muted">No matching messages.</p>
          <button
            v-for="hit in searchResults"
            :key="hit.id"
            type="button"
            class="flex w-full items-baseline justify-between gap-2 border-b border-seam-soft px-3 py-2 text-left text-[12px] last:border-b-0 hover:bg-(--nf-row-hover)"
            @click="jumpToMessage(hit.id)"
          >
            <span class="truncate text-default">{{ hit.content }}</span>
            <span class="shrink-0 font-mono text-[9px] text-dimmed">{{ formatDateDivider(hit.timestamp, now.getTime()) }} {{ formatTime(hit.timestamp) }}</span>
          </button>
        </div>
      </div>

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
      <div class="relative flex min-h-0 flex-1 flex-col bg-default">
        <div ref="messages-el" class="flex-1 overflow-y-auto" @scroll.passive="updateNearBottom">
          <div class="flex items-center gap-2 px-4 pt-2.5 font-mono text-[9px] font-bold tracking-[0.16em] text-dimmed lg:mx-auto lg:max-w-[880px] lg:px-7 lg:pt-3" aria-hidden="true">
            <UIcon name="i-lucide-lock" class="size-[13px]" />
            <span>E2E</span>
            <span class="nf-rule" />
          </div>

          <div v-if="hasMore[peerId]" class="flex justify-center pt-3">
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
            description="Say hello!"
            class="mt-10"
          />

          <div class="px-3.5 py-3 lg:mx-auto lg:max-w-[880px] lg:px-7 lg:pb-4">
            <template v-for="item in timeline" :key="item.key">
              <!-- Date divider -->
              <div v-if="item.type === 'date'" class="my-4 flex items-center gap-2.5 first:mt-1" aria-hidden="true">
                <span class="h-px flex-1 bg-seam-soft" />
                <span class="label text-[9px]">{{ item.label }}</span>
                <span class="h-px flex-1 bg-seam-soft" />
              </div>

              <!-- Call history event -->
              <div v-else-if="item.type === 'call'" class="my-3 flex justify-center">
                <span
                  class="inline-flex items-center gap-2 rounded-[3px] border border-seam-soft bg-panel px-3 py-1.5 font-mono text-[10px] font-bold tracking-[0.1em] uppercase"
                  :class="item.entry.status === 'missed' ? 'text-error' : 'text-muted'"
                >
                  <UIcon :name="item.entry.video ? 'i-lucide-video' : 'i-lucide-phone'" class="size-3.5" />
                  <span>{{ callEventLabel(item.entry) }}</span>
                  <span class="text-dimmed">{{ formatTime(item.entry.timestamp) }}</span>
                </span>
              </div>

              <!-- Message row -->
              <div
                v-else
                :data-msg-id="item.msg.id"
                class="group flex flex-col"
                :class="[
                  item.msg.direction === 'out' ? 'items-end' : 'items-start',
                  item.grouped ? 'mt-1' : 'mt-3.5',
                ]"
              >
                <!-- Sender label + time (hidden when grouped with previous) -->
                <div
                  v-if="!item.grouped"
                  class="mb-1.5 flex gap-2 font-mono text-[9px] leading-none font-bold tracking-[0.14em] text-dimmed"
                  :class="item.msg.direction === 'out' ? 'flex-row-reverse' : ''"
                >
                  <span :class="item.msg.direction === 'out' ? 'text-primary' : ''">
                    {{ item.msg.direction === "out" ? "YOU" : contactName.toUpperCase() }}
                  </span>
                  <span>{{ formatTime(item.msg.timestamp) }}</span>
                </div>

                <!-- Bubble + inline hover/tap actions -->
                <div
                  class="flex max-w-full items-center gap-1.5"
                  :class="item.msg.direction === 'out' ? 'flex-row-reverse' : 'flex-row'"
                >
                  <!-- Text message -->
                  <div
                    v-if="item.msg.kind === 'text'"
                    class="max-w-[82vw] rounded-[4px] px-3 py-2 text-[14px] leading-[1.42] break-words whitespace-pre-wrap select-text md:max-w-[460px] lg:max-w-[520px]"
                    :class="item.msg.direction === 'out'
                      ? 'rounded-tr-none bg-primary text-inverted'
                      : 'rounded-tl-none border border-seam-soft bg-(--nf-bubble-in) text-default'"
                  >
                    <div
                      v-if="item.msg.replyPreview"
                      class="mb-1.5 rounded-[2px] border-l-2 px-2 py-1 text-[11.5px] leading-snug"
                      :class="item.msg.direction === 'out'
                        ? 'border-white/60 bg-black/20 text-inverted/85'
                        : 'border-primary bg-well/60 text-muted'"
                    >
                      {{ item.msg.replyPreview }}
                    </div>
                    <LinkifiedText :text="item.msg.content" :inverted="item.msg.direction === 'out'" />
                  </div>

                  <!-- Voice message -->
                  <VoiceMessage v-else-if="item.msg.kind === 'voice'" :message="item.msg" />

                  <!-- File message -->
                  <FileMessage
                    v-else
                    :message="item.msg"
                    @accept="acceptFile(item.msg)"
                    @decline="declineFile(item.msg)"
                    @cancel-download="handleCancelDownload(item.msg)"
                    @cancel-offer="handleCancelOffer(item.msg)"
                    @retry-offer="handleRetryOffer(item.msg)"
                  />

                  <!-- Per-message actions: Reply / Copy / Delete -->
                  <div class="flex shrink-0 items-center gap-0.5 opacity-60 transition-opacity group-hover:opacity-100 focus-within:opacity-100 sm:opacity-0">
                    <UButton
                      size="xs"
                      variant="ghost"
                      color="neutral"
                      icon="i-lucide-reply"
                      aria-label="Reply"
                      title="Reply"
                      @click="startReply(item.msg)"
                    />
                    <UButton
                      v-if="item.msg.kind === 'text'"
                      size="xs"
                      variant="ghost"
                      color="neutral"
                      icon="i-lucide-copy"
                      aria-label="Copy text"
                      title="Copy text"
                      @click="handleCopyMessage(item.msg)"
                    />
                    <UButton
                      size="xs"
                      variant="ghost"
                      color="error"
                      icon="i-lucide-trash-2"
                      aria-label="Delete message"
                      title="Delete message"
                      @click="handleDeleteMessage(item.msg)"
                    />
                  </div>
                </div>

                <!-- Delivery status for outgoing text/voice -->
                <template v-if="item.msg.direction === 'out' && item.msg.kind !== 'file'">
                  <div v-if="item.msg.status === 'failed' || item.msg.status === 'queued'" class="mt-1 flex flex-col items-end">
                    <UButton
                      variant="link"
                      :color="item.msg.status === 'failed' ? 'error' : 'warning'"
                      icon="i-lucide-refresh-cw"
                      class="min-h-[28px] text-[9px] tracking-[0.14em]"
                      :label="`${item.msg.status === 'failed' ? 'Failed' : 'Queued'} · retry`"
                      :ui="{ leadingIcon: 'size-3' }"
                      @click="retry(item.msg)"
                    />
                    <p v-if="item.msg.failReason" class="max-w-[300px] text-right text-[11px] text-error/90">
                      {{ item.msg.failReason }}
                    </p>
                  </div>
                  <div v-else class="mt-1 font-mono text-[9px] font-bold tracking-[0.14em] text-dimmed">
                    <template v-if="item.msg.status === 'sending'">SENDING…</template>
                    <template v-else-if="item.msg.status === 'delivered'">✓✓ DELIVERED</template>
                    <template v-else-if="item.msg.status === 'sent'">✓ SENT</template>
                  </div>
                </template>
              </div>
            </template>
          </div>
        </div>

        <!-- "New messages ↓" pill when scrolled up -->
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
        v-if="replyTo && !blocked"
        class="flex shrink-0 items-center gap-2 border-t border-seam-soft bg-module px-3.5 py-2 lg:px-[max(1rem,calc((100%-880px)/2+1rem))]"
      >
        <UIcon name="i-lucide-reply" class="size-3.5 shrink-0 text-primary" />
        <div class="min-w-0 flex-1">
          <p class="font-mono text-[9px] font-bold tracking-[0.12em] text-primary uppercase">
            Replying to {{ replyTo.direction === 'out' ? 'You' : contactName }}
          </p>
          <p class="truncate text-[12px] text-muted">{{ replyPreviewText(replyTo) }}</p>
        </div>
        <UButton icon="i-lucide-x" size="xs" color="neutral" variant="ghost" aria-label="Cancel reply" @click="replyTo = null" />
      </div>

      <!-- Composer -->
      <form
        v-if="!blocked"
        class="flex shrink-0 items-end gap-2 border-t border-seam bg-panel px-3 py-2.5 lg:px-[max(1rem,calc((100%-880px)/2+1rem))]"
        @submit.prevent="send"
      >
        <template v-if="recording">
          <UButton
            icon="i-lucide-x"
            color="neutral"
            aria-label="Cancel recording"
            @click="stopVoiceRecording(true)"
          />
          <div class="flex min-w-0 flex-1 items-center gap-2.5 rounded-[4px] border border-error/50 bg-well px-3 py-2">
            <StatusLed color="error" blink />
            <span class="font-mono text-[11px] font-bold tracking-[0.12em] text-error uppercase">Recording</span>
            <span class="font-mono text-[11px] text-highlighted tabular-nums">{{ formatVoiceDuration(recordingMs) }}</span>
          </div>
          <UButton
            icon="i-lucide-send"
            variant="solid"
            color="primary"
            aria-label="Send voice note"
            @click="stopVoiceRecording(false)"
          />
        </template>

        <template v-else>
          <UButton
            icon="i-lucide-paperclip"
            color="neutral"
            :loading="attaching"
            title="Attach file"
            aria-label="Attach file"
            @click="attachFile"
          />

          <UTextarea
            v-model="inputText"
            :rows="1"
            autoresize
            :maxrows="5"
            :placeholder="`Message ${contactName}…`"
            aria-label="Message"
            class="min-w-0 flex-1"
            @keydown="onComposerKeydown"
          />

          <UButton
            v-if="!inputText.trim()"
            icon="i-lucide-mic"
            color="neutral"
            :loading="sendingVoice"
            title="Record voice note"
            aria-label="Record voice note"
            @click="startVoiceRecording"
          />

          <UButton
            v-else
            type="submit"
            icon="i-lucide-send"
            variant="solid"
            class="shrink-0"
            :disabled="!inputText.trim() || sending"
            aria-label="Send"
          />
        </template>
      </form>

    </div>

    <QrScanner v-model:open="relayScannerOpen" @scan="updateRelayFromQr" />

    <UModal v-model:open="deleteConvModalOpen" title="Delete conversation" :ui="{ content: 'md:max-w-[400px]' }">
      <template #body>
        <p class="text-[13px] text-muted">
          Delete all local messages with <strong class="text-highlighted">{{ contactName }}</strong>? This only clears history on this device.
        </p>
      </template>
      <template #footer>
        <div class="flex w-full gap-2">
          <UButton label="Cancel" color="neutral" class="flex-1" block @click="deleteConvModalOpen = false" />
          <UButton label="Delete" color="error" variant="solid" class="flex-1" block :loading="deletingConv" @click="confirmDeleteConversation" />
        </div>
      </template>
    </UModal>
  </div>
</template>
