import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { computed, ref, watch } from "vue";
import { androidAlertBridge, androidBridge } from "~/utils/androidBridge";
import { blobToBase64 } from "~/utils/format";
import { isMobileDevice } from "~/utils/platform";
import { useContacts } from "./useContacts";
import { onIdentityChanged } from "./useNodeRuntime";
import { useSettings } from "./useSettings";

// DMs are persisted in SQLite by the backend (storage.rs). This composable is
// a view over that store: it hydrates from get_conversations/get_dm_messages
// and folds the backend's DM events into the in-memory copy. Delivery and
// retry (the durable outbox) are the backend's job.

export type DmStatus =
  | "queued" | "sending" | "sent" | "delivered" | "failed"
  | "offered" | "receiving" | "completed" | "rejected" | "cancelled";

// storage.rs StoredDmMessage (camelCase).
export interface StoredDmMessage {
  id: string;
  peerId: string;
  direction: "in" | "out";
  kind: "text" | "file" | "voice";
  content: string;
  fileName?: string | null;
  fileSize?: number | null;
  fileHash?: string | null;
  localPath?: string | null;
  replyToId?: string | null;
  replyPreview?: string | null;
  voiceDurationMs?: number | null;
  status: DmStatus;
  failReason?: string | null;
  timestamp: number;
  isRead: boolean;
  isRequest: boolean;
}

export interface CallHistoryEntry {
  id: string;
  peerId: string;
  direction: "in" | "out";
  status: "answered" | "missed" | "declined" | "cancelled";
  video: boolean;
  durationSecs: number;
  timestamp: number;
}

// Plus live, never-persisted receive progress for file transfers.
export interface DmMessage extends StoredDmMessage {
  received?: number;
  total?: number;
}

export interface ConversationSummary {
  peerId: string;
  lastMessage?: StoredDmMessage | null;
  unreadCount: number;
  isRequest: boolean;
}

export interface ConversationListItem {
  peerId: string;
  lastMessage: DmMessage | null;
  unreadCount: number;
  isRequest: boolean;
}

/** Largest file the webview may stage as base64 (blobs.rs MAX_STAGED_FILE_SIZE). */
export const MAX_STAGED_FILE_BYTES = 50 * 1024 * 1024;
const DM_PAGE_SIZE = 200;

// Loaded messages per peer (deep: messages are mutated in place).
const conversations = ref<Record<string, DmMessage[]>>({});
// Per-peer list metadata, also for peers whose history isn't loaded yet.
const lastMessages = ref<Record<string, DmMessage | null>>({});
const unreadCounts = ref<Record<string, number>>({});
// Peers whose conversation started as a message request (from a non-contact).
const requestPeers = ref<Record<string, boolean>>({});
// Whether older pages may still exist in SQLite for a conversation.
const hasMore = ref<Record<string, boolean>>({});
const totalUnread = computed(() => {
  const { isBlocked } = useContacts();
  let sum = 0;
  for (const [peerId, count] of Object.entries(unreadCounts.value)) {
    if (!isBlocked(peerId)) sum += count;
  }
  return sum;
});

let blockedWatchStarted = false;
let stopBlockedWatch: (() => void) | null = null;
function ensureBlockedWatch() {
  if (blockedWatchStarted) return;
  blockedWatchStarted = true;
  const contactsStore = useContacts();
  if (!contactsStore.contacts) return;
  stopBlockedWatch = watch(contactsStore.contacts, (list) => {
    for (const c of list) {
      if (c.blocked && (unreadCounts.value[c.node_id] ?? 0) > 0) {
        unreadCounts.value[c.node_id] = 0;
      }
    }
  }, { deep: false });
}

const conversationList = computed<ConversationListItem[]>(() => {
  const peers = new Set([...Object.keys(lastMessages.value), ...Object.keys(conversations.value)]);
  const items: ConversationListItem[] = [];
  for (const peerId of peers) {
    const lastMessage = lastMessages.value[peerId] ?? null;
    if (!lastMessage) continue;
    items.push({
      peerId,
      lastMessage,
      unreadCount: unreadCounts.value[peerId] ?? 0,
      isRequest: requestPeers.value[peerId] === true,
    });
  }
  return items.sort((a, b) => (b.lastMessage?.timestamp ?? 0) - (a.lastMessage?.timestamp ?? 0));
});

// Conversation the DM page is showing; its incoming messages don't count as unread.
let activeConversation: string | null = null;
// Peers the backend confirmed a live DM connection for ("dm-connected").
const connectedPeers = new Set<string>();
// Peers with an in-flight connect_dm, to de-dup concurrent dials.
const connectingPeers = new Set<string>();
// Peers whose most recent connect_dm attempt failed — cleared on dm-connected.
const connectErrors = ref<Record<string, boolean>>({});

let listenersPromise: Promise<void> | null = null;
let hydratePromise: Promise<void> | null = null;
let dmUnlisteners: UnlistenFn[] = [];

// ── Local store helpers ──────────────────────────────────────────────

// Text delivery only moves forward: an ack ("delivered") can race the
// "sent" status event. queued/sending/failed share the lowest rank so a
// failed message can be retried.
const TEXT_RANK: Partial<Record<DmStatus, number>> = { queued: 0, sending: 0, failed: 0, sent: 1, delivered: 2 };

function canMoveTo(message: DmMessage, status: DmStatus): boolean {
  if (message.kind !== "text") return true;
  return (TEXT_RANK[status] ?? 0) >= (TEXT_RANK[message.status] ?? 0);
}

function findMessage(peerId: string, id: string): DmMessage | undefined {
  return conversations.value[peerId]?.find(m => m.id === id);
}

function setLastMessage(peerId: string, message: DmMessage) {
  const current = lastMessages.value[peerId];
  if (!current || current.id === message.id || message.timestamp >= current.timestamp) {
    lastMessages.value[peerId] = message;
  }
}

/** Inserts or merges a stored row; returns true if it was new. */
function upsertMessage(row: StoredDmMessage): boolean {
  const list = (conversations.value[row.peerId] ??= []);
  const existing = list.find(m => m.id === row.id);
  if (existing) {
    const { status, ...rest } = row;
    Object.assign(existing, rest);
    if (canMoveTo(existing, status)) existing.status = status;
    setLastMessage(row.peerId, existing);
    return false;
  }
  const message: DmMessage = { ...row };
  // Keep chronological order; new rows are almost always the newest.
  let at = list.length;
  while (at > 0 && list[at - 1]!.timestamp > message.timestamp) at -= 1;
  list.splice(at, 0, message);
  setLastMessage(row.peerId, list.find(m => m.id === row.id)!);
  return true;
}

function updateMessage(peerId: string, id: string, patch: Partial<DmMessage>) {
  const targets = [findMessage(peerId, id), lastMessages.value[peerId]];
  for (const target of new Set(targets)) {
    if (!target || target.id !== id) continue;
    const { status, ...rest } = patch;
    Object.assign(target, rest);
    if (status && canMoveTo(target, status)) target.status = status;
  }
}

function markIncoming(peerId: string, isRequest: boolean) {
  if (isRequest) requestPeers.value[peerId] = true;
  if (activeConversation === peerId) {
    // Shown right away: keep the persisted read state in step.
    invoke("mark_dm_read", { peerId }).catch(() => {});
  } else {
    unreadCounts.value[peerId] = (unreadCounts.value[peerId] ?? 0) + 1;
  }
}

const PREVIEW_MAX_CHARS = 100;

function notificationPreview(row: StoredDmMessage): string {
  if (row.kind === "file") return `Sent a file: ${row.fileName || "file"}`;
  if (row.kind === "voice") return "Sent a voice note";
  const chars = [...row.content.trim()];
  if (chars.length === 0) return "New message";
  return chars.length > PREVIEW_MAX_CHARS ? `${chars.slice(0, PREVIEW_MAX_CHARS).join("").trimEnd()}…` : chars.join("");
}

// Android only; desktop alerts come from the Rust backend.
function notifyIncoming(row: StoredDmMessage) {
  const bridge = androidAlertBridge(useSettings().settings.value.notificationsEnabled);
  const contacts = useContacts();
  if (!bridge || contacts.isBlocked(row.peerId)) return;
  bridge.notifyMessage(contacts.displayName(row.peerId), notificationPreview(row), row.peerId);
}

function resetStore() {
  conversations.value = {};
  lastMessages.value = {};
  unreadCounts.value = {};
  requestPeers.value = {};
  hasMore.value = {};
  connectErrors.value = {};
  connectedPeers.clear();
  connectingPeers.clear();
}

// ── Hydration ────────────────────────────────────────────────────────

// Conversation list from SQLite. Retried by the next useDM() on failure.
function hydrate(): Promise<void> {
  hydratePromise ??= (async () => {
    try {
      const summaries = await invoke<ConversationSummary[]>("get_conversations");
      for (const summary of summaries ?? []) {
        const { peerId } = summary;
        if (summary.lastMessage) setLastMessage(peerId, { ...summary.lastMessage });
        // Skip restoring unread counts for the already-open conversation;
        // otherwise events that raced the snapshot already counted themselves.
        if (peerId === activeConversation) {
          unreadCounts.value[peerId] = 0;
        } else {
          unreadCounts.value[peerId] = Math.max(unreadCounts.value[peerId] ?? 0, summary.unreadCount ?? 0);
        }
        if (summary.isRequest) requestPeers.value[peerId] = true;
      }
    } catch (error) {
      console.warn("[dm] get_conversations failed:", error);
      hydratePromise = null;
    }
  })();
  return hydratePromise;
}

// One conversation's history. Rows already in memory (live events that raced
// the query) are merged by id, never duplicated.
async function loadMessages(peerId: string): Promise<void> {
  try {
    const rows = await invoke<StoredDmMessage[]>("get_dm_messages", { peerId, limit: DM_PAGE_SIZE });
    for (const row of rows ?? []) upsertMessage(row);
    hasMore.value[peerId] = (rows?.length ?? 0) >= DM_PAGE_SIZE;
    if (rows?.some(row => row.isRequest)) requestPeers.value[peerId] = true;
  } catch (error) {
    console.warn("[dm] get_dm_messages failed:", error);
  }
}

async function loadOlderMessages(peerId: string): Promise<number> {
  const list = conversations.value[peerId];
  const oldest = list?.[0];
  if (!oldest) return 0;
  try {
    const rows = await invoke<StoredDmMessage[]>("get_dm_messages", {
      peerId,
      limit: DM_PAGE_SIZE,
      beforeTimestamp: oldest.timestamp,
      beforeId: oldest.id,
    });
    let added = 0;
    for (const row of rows ?? []) {
      if (upsertMessage(row)) added += 1;
    }
    hasMore.value[peerId] = (rows?.length ?? 0) >= DM_PAGE_SIZE;
    return added;
  } catch (error) {
    console.warn("[dm] get_dm_messages (older) failed:", error);
    return 0;
  }
}

// ── Backend events ───────────────────────────────────────────────────

interface DmReceivedPayload {
  peer_id?: string;
  message?: { type?: string; content?: string; timestamp?: number; id?: string };
  isRequest?: boolean;
  stored?: StoredDmMessage;
}

function onDmReceived(payload: DmReceivedPayload) {
  const peerId = payload?.peer_id;
  if (!peerId) return;
  let row = payload.stored;
  if (!row) {
    // Only persisted texts carry `stored`; anything else isn't a chat line.
    const message = payload.message;
    if (message?.type !== "text" || typeof message.content !== "string") return;
    row = {
      id: message.id || `live-${Date.now()}-${Math.random().toString(36).slice(2)}`,
      peerId,
      direction: "in",
      kind: "text",
      content: message.content,
      status: "delivered",
      timestamp: Date.now(),
      isRead: false,
      isRequest: payload.isRequest === true,
    };
  }
  if (upsertMessage(row)) {
    markIncoming(peerId, payload.isRequest === true || row.isRequest);
    notifyIncoming(row);
  }
}

async function registerListeners(): Promise<void> {
  const registrations: Array<Promise<UnlistenFn>> = [
    listen<DmReceivedPayload>("dm-received", event => onDmReceived(event.payload)),

    listen<{ peer_id?: string; id?: string; status?: DmStatus; reason?: string | null }>("dm-status-changed", (event) => {
      const { peer_id, id, status, reason } = event.payload ?? {};
      if (!peer_id || !id || !status) return;
      updateMessage(peer_id, id, {
        status,
        failReason: status === "failed" || status === "queued" ? reason ?? null : null,
      });
    }),

    listen<{ peer_id?: string; id?: string }>("dm-ack-received", (event) => {
      const { peer_id, id } = event.payload ?? {};
      if (peer_id && id) updateMessage(peer_id, id, { status: "delivered" });
    }),

    listen<{ peer_id?: string; file_id?: string; message?: StoredDmMessage }>("dm-file-offered", (event) => {
      const { peer_id, message } = event.payload ?? {};
      if (!peer_id || !message) return;
      if (upsertMessage(message)) {
        markIncoming(peer_id, message.isRequest);
        notifyIncoming(message);
      }
    }),

    listen<{ peer_id?: string; file_id?: string; received?: number; total?: number }>("dm-file-progress", (event) => {
      const { peer_id, file_id, received, total } = event.payload ?? {};
      if (!peer_id || !file_id) return;
      const message = findMessage(peer_id, file_id);
      if (!message) return;
      message.received = received ?? 0;
      message.total = total || message.fileSize || 0;
      if (message.status === "offered" || message.status === "failed") message.status = "receiving";
    }),

    listen<{ peer_id?: string; file_id?: string; local_path?: string }>("dm-file-saved", (event) => {
      const { peer_id, file_id, local_path } = event.payload ?? {};
      if (!peer_id || !file_id) return;
      updateMessage(peer_id, file_id, { status: "completed", localPath: local_path ?? null, failReason: null });
    }),

    // Sender side: the recipient saved our file.
    listen<{ peer_id?: string; file_id?: string }>("dm-file-completed", (event) => {
      const { peer_id, file_id } = event.payload ?? {};
      if (peer_id && file_id) updateMessage(peer_id, file_id, { status: "completed", failReason: null });
    }),

    // Receiver: the download failed. Sender: the recipient declined it (the
    // backend stores that as "rejected"). Matched by the transfer's real id
    // whatever the local path, and the reason is always kept.
    listen<{ peer_id?: string; file_id?: string; reason?: string | null }>("dm-file-transfer-failed", (event) => {
      const { peer_id, file_id, reason } = event.payload ?? {};
      if (!peer_id || !file_id) return;
      const message = findMessage(peer_id, file_id) ?? lastMessages.value[peer_id];
      const outgoing = message?.id === file_id ? message.direction === "out" : false;
      updateMessage(peer_id, file_id, {
        status: outgoing ? "rejected" : "failed",
        failReason: reason || (outgoing ? "declined" : "transfer failed"),
      });
    }),

    listen<{ peer_id?: string }>("dm-connected", (event) => {
      const peerId = event.payload?.peer_id;
      if (!peerId) return;
      connectedPeers.add(peerId);
      delete connectErrors.value[peerId];
    }),

    listen<{ peer_id?: string }>("dm-disconnected", (event) => {
      const peerId = event.payload?.peer_id;
      if (peerId) connectedPeers.delete(peerId);
    }),
  ];
  const settled = await Promise.allSettled(registrations);
  for (const result of settled) {
    if (result.status === "fulfilled") dmUnlisteners.push(result.value);
  }
  const failed = settled.find(result => result.status === "rejected");
  if (failed) throw (failed as PromiseRejectedResult).reason;
}

function destroyListeners() {
  for (const unlisten of dmUnlisteners.splice(0)) unlisten();
  listenersPromise = null;
}

// Listeners first, then the snapshot, so nothing emitted in between is lost.
// A failed registration rolls back fully, so a later call can retry.
function initDmListeners(): Promise<void> {
  listenersPromise ??= registerListeners().catch((error) => {
    console.warn("[dm] listener init failed:", error);
    destroyListeners();
    throw error;
  });
  return listenersPromise.then(hydrate, () => {});
}

const offIdentityChanged = onIdentityChanged(async () => {
  resetStore();
  hydratePromise = null;
  await hydrate();
  if (activeConversation) await loadMessages(activeConversation);
});

// ── File staging ─────────────────────────────────────────────────────

// Mobile: the native picker hands out content:// URIs Rust can't open, so the
// webview reads the bytes itself and stages them.
function pickFileInWebview(): Promise<File | null> {
  return new Promise((resolve) => {
    const input = document.createElement("input");
    input.type = "file";
    input.style.display = "none";
    let settled = false;
    let focusTimer: ReturnType<typeof setTimeout> | null = null;
    const onFocus = () => {
      if (focusTimer !== null) clearTimeout(focusTimer);
      focusTimer = setTimeout(() => finish(input.files?.[0] ?? null), 500);
    };
    const finish = (file: File | null) => {
      if (settled) return;
      settled = true;
      if (focusTimer !== null) {
        clearTimeout(focusTimer);
        focusTimer = null;
      }
      window.removeEventListener("focus", onFocus);
      input.remove();
      resolve(file);
    };
    input.addEventListener("change", () => finish(input.files?.[0] ?? null));
    input.addEventListener("cancel", () => finish(null));
    window.addEventListener("focus", onFocus);
    document.body.appendChild(input);
    input.click();
  });
}

async function stageFile(peerId: string, file: File): Promise<StoredDmMessage> {
  if (file.size === 0) throw new Error("File is empty");
  if (file.size > MAX_STAGED_FILE_BYTES) {
    throw new Error(`File is too large (max ${MAX_STAGED_FILE_BYTES / 1024 / 1024} MB on this device)`);
  }
  const bytesBase64 = await blobToBase64(file);
  return await invoke<StoredDmMessage>("send_staged_file", { peerId, name: file.name || "file", bytesBase64 });
}

// ── Public API ───────────────────────────────────────────────────────

async function dial(peerId: string) {
  if (connectedPeers.has(peerId) || connectingPeers.has(peerId)) return;
  connectingPeers.add(peerId);
  try {
    // "dm-connected" is the source of truth for connectedPeers; the backend
    // flushes queued texts itself once the connection is up.
    await invoke("connect_dm", { nodeId: peerId });
    delete connectErrors.value[peerId];
  } catch (error) {
    console.warn("[dm] connect_dm failed:", error);
    connectErrors.value[peerId] = true;
  } finally {
    connectingPeers.delete(peerId);
  }
}

export function useDM() {
  // Auto-initialize so passive consumers (TabBar, messages page) see events.
  void initDmListeners();
  ensureBlockedWatch();

  /** Marks `peerId` as the open conversation and dials it. */
  async function connect(peerId: string) {
    activeConversation = peerId;
    await dial(peerId);
  }

  /** Re-dial after a failure (the "retry connection" action). */
  async function reconnect(peerId: string) {
    delete connectErrors.value[peerId];
    connectedPeers.delete(peerId);
    await dial(peerId);
  }

  /** Open a conversation: load its history, mark it read, then dial. */
  async function openConversation(peerId: string) {
    activeConversation = peerId;
    markRead(peerId);
    await Promise.all([loadMessages(peerId), dial(peerId)]);
  }

  // Persisted first and returned straight away (status sending/queued);
  // delivery progress arrives as dm-status-changed. Throws if the backend
  // refused to store it (invalid length, node not running).
  async function sendText(
    peerId: string,
    content: string,
    reply?: { replyToId: string; replyPreview: string },
  ): Promise<DmMessage> {
    const args = reply
      ? { peerId, content, replyToId: reply.replyToId, replyPreview: reply.replyPreview }
      : { peerId, content };
    const row = await invoke<StoredDmMessage>("send_dm_text", args);
    upsertMessage(row);
    return findMessage(row.peerId, row.id)!;
  }

  async function deleteMessage(peerId: string, messageId: string): Promise<boolean> {
    const deleted = await invoke<boolean>("delete_dm_message", { peerId, messageId });
    if (deleted) {
      const list = conversations.value[peerId];
      if (list) {
        const idx = list.findIndex(m => m.id === messageId);
        if (idx >= 0) list.splice(idx, 1);
      }
      if (lastMessages.value[peerId]?.id === messageId) {
        const remaining = conversations.value[peerId];
        lastMessages.value[peerId] = remaining && remaining.length > 0 ? remaining[remaining.length - 1]! : null;
      }
    }
    return deleted;
  }

  async function searchMessages(query: string, peerId?: string, limit = 50): Promise<StoredDmMessage[]> {
    const q = query.trim();
    if (!q) return [];
    const args: Record<string, unknown> = { query: q, limit };
    if (peerId) args.peerId = peerId;
    return (await invoke<StoredDmMessage[]>("search_dm_messages", args)) ?? [];
  }

  async function retryMessage(id: string): Promise<void> {
    const row = await invoke<StoredDmMessage>("retry_dm_message", { id });
    upsertMessage({ ...row, status: "sending", failReason: null });
  }

  /**
   * Pick a file and offer it to `peerId`. Resolves null when the user
   * cancelled the picker; throws (for the caller to toast) on failure.
   */
  async function sendFile(peerId: string): Promise<DmMessage | null> {
    let row: StoredDmMessage | null;
    if (isMobileDevice()) {
      const file = await pickFileInWebview();
      if (!file) return null;
      row = await stageFile(peerId, file);
    } else {
      row = await invoke<StoredDmMessage | null>("pick_and_send_file", { peerId });
    }
    if (!row) return null;
    upsertMessage(row);
    return findMessage(row.peerId, row.id) ?? null;
  }

  /** Stage and send an already-selected File (drag-and-drop or clipboard paste). */
  async function sendFileObject(peerId: string, file: File): Promise<DmMessage | null> {
    const row = await stageFile(peerId, file);
    upsertMessage(row);
    return findMessage(row.peerId, row.id) ?? null;
  }

  async function acceptFileOffer(peerId: string, fileId: string): Promise<void> {
    const row = await invoke<StoredDmMessage>("accept_file_offer", { peerId, fileId });
    upsertMessage(row);
  }

  async function rejectFileOffer(peerId: string, fileId: string, reason?: string): Promise<void> {
    const row = await invoke<StoredDmMessage>("reject_file_offer", { peerId, fileId, reason });
    upsertMessage(row);
  }

  async function cancelFileDownload(peerId: string, messageId: string): Promise<boolean> {
    const cancelled = await invoke<boolean>("cancel_file_download", { peerId, messageId });
    if (cancelled) {
      updateMessage(peerId, messageId, { status: "failed", failReason: "cancelled" });
    }
    return cancelled;
  }

  async function cancelFileOffer(peerId: string, messageId: string): Promise<void> {
    const row = await invoke<StoredDmMessage>("cancel_file_offer", { peerId, messageId });
    upsertMessage(row);
  }

  async function retryFileOffer(peerId: string, messageId: string): Promise<void> {
    const row = await invoke<StoredDmMessage>("retry_file_offer", { peerId, messageId });
    upsertMessage(row);
  }

  async function sendVoiceNote(peerId: string, audioBase64: string, mime: string, durationMs: number): Promise<DmMessage> {
    const row = await invoke<StoredDmMessage>("send_voice_note", { peerId, audioBase64, mime, durationMs });
    upsertMessage(row);
    return findMessage(row.peerId, row.id)!;
  }

  async function readVoiceNote(pathOrId: string): Promise<{ dataBase64: string; mime: string }> {
    return await invoke<{ dataBase64: string; mime: string }>("read_voice_note", { pathOrId });
  }

  async function listCallHistory(peerId?: string, limit = 100): Promise<CallHistoryEntry[]> {
    try {
      const args: Record<string, unknown> = { limit };
      if (peerId) args.peerId = peerId;
      return (await invoke<CallHistoryEntry[]>("list_call_history", args)) ?? [];
    } catch (error) {
      console.warn("[dm] list_call_history failed:", error);
      return [];
    }
  }

  function markRead(peerId: string) {
    const hadUnread = (unreadCounts.value[peerId] ?? 0) > 0;
    unreadCounts.value[peerId] = 0;
    androidBridge()?.cancelMessageNotification(peerId);
    if (hadUnread || activeConversation === peerId) {
      invoke("mark_dm_read", { peerId }).catch((error) => {
        console.warn("[dm] mark_dm_read failed:", error);
      });
    }
  }

  async function deleteConversation(peerId: string): Promise<void> {
    await invoke("delete_conversation", { peerId });
    delete conversations.value[peerId];
    delete lastMessages.value[peerId];
    delete unreadCounts.value[peerId];
    delete requestPeers.value[peerId];
    delete hasMore.value[peerId];
    delete connectErrors.value[peerId];
  }

  // Accepting a request (adding the sender as a contact) moves the
  // conversation to Chats.
  function clearRequest(peerId: string) {
    delete requestPeers.value[peerId];
  }

  // Only clear if it's still ours: on /dm/A → /dm/B the new conversation may
  // already be active.
  function clearActiveConversation(peerId: string) {
    if (activeConversation === peerId) activeConversation = null;
  }

  return {
    conversations, lastMessages, unreadCounts, requestPeers, hasMore, totalUnread, conversationList, connectErrors,
    connect, reconnect, openConversation, clearActiveConversation, loadMessages, loadOlderMessages,
    sendText, deleteMessage, searchMessages, retryMessage,
    sendFile, sendFileObject, acceptFileOffer, rejectFileOffer,
    cancelFileDownload, cancelFileOffer, retryFileOffer,
    sendVoiceNote, readVoiceNote, listCallHistory,
    markRead, deleteConversation, clearRequest,
  };
}

// HMR: drop listeners and cached state so a reloaded module starts clean.
if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    offIdentityChanged();
    stopBlockedWatch?.();
    stopBlockedWatch = null;
    blockedWatchStarted = false;
    destroyListeners();
    hydratePromise = null;
    resetStore();
  });
}
