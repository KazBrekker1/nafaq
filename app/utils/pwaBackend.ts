/**
 * Browser / iOS Safari PWA backend for Nafaq.
 *
 * When running outside Tauri (no `window.__TAURI_INTERNALS__`), this module
 * backs the app's existing `@tauri-apps/api/core` (`invoke`) and
 * `@tauri-apps/api/event` (`listen`) calls using:
 *   1. `NafaqWasmNode` (`public/wasm/nafaq_wasm.js`) — an Iroh 1.6 QUIC node
 *      running over encrypted WebSockets through Nafaq's relay.
 *   2. IndexedDB (`nafaq-pwa-v1`) with an in-memory mirror/fallback so the
 *      user's Ed25519 identity, contacts, DMs, voice notes, call history,
 *      settings, and group chats persist locally on the device.
 */

import type { Contact } from "~/composables/useContacts";
import type { CallHistoryEntry, DmStatus, StoredDmMessage } from "~/composables/useDM";
import type { GroupMember, GroupMessage, GroupRoomSummary } from "~/composables/useGroupDM";
import type { ParsedContactAddress, ParsedRelaySetup, ShareAddress } from "~/composables/useRelayConfig";
import type { AppSettings } from "~/composables/useSettings";
import { relayHost } from "~/utils/format";

const DEFAULT_RELAY_URL = "https://iroh-relay.sanad.ink";
const RELAY_SETUP_PREFIX = "nafaq-relay-v1:";
const HEX_NODE_ID_RE = /^[a-f0-9]{64}$/;
const MAX_SETUP_URI_LEN = 4096;
const MAX_NAME_LEN = 64;
const MAX_TOKEN_LEN = 512;
const DB_NAME = "nafaq-pwa-v1";
const DB_VERSION = 1;
const STORE_KV = "kv";

export interface WasmNodeLike {
  node_id(): string;
  secret_key_hex(): string;
  relay_url(): string;
  send_dm_json(peerId: string, peerRelayUrl: string | undefined, dmMessageJson: string): Promise<string>;
  get_peer_connection_path?(peerId: string): string;
  shutdown(): Promise<void>;
}

interface WasmModuleLike {
  default: (moduleOrPath?: string | URL) => Promise<unknown>;
  NafaqWasmNode: {
    start(
      secretKeyHex: string | undefined,
      relayUrl: string,
      onEvent: (json: string) => void,
    ): Promise<WasmNodeLike>;
  };
}

interface StoredGroupRoom {
  id: string;
  name: string;
  createdBy: string;
  createdAt: number;
  updatedAt: number;
  members: GroupMember[];
}

interface StoredVoiceBlob {
  dataBase64: string;
  mime: string;
}

interface RelayPresetRecord {
  id: string;
  name: string;
  url: string;
  authToken?: string | null;
  isDefault: boolean;
}

interface PersistedState {
  secretKeyHex: string | null;
  nodeId: string | null;
  pinnedName: string | null;
  activeRelayId: string;
  activeRelayUrl: string;
  relayPresets: RelayPresetRecord[];
  contacts: Contact[];
  messages: StoredDmMessage[];
  callHistory: CallHistoryEntry[];
  groupRooms: StoredGroupRoom[];
  groupMessages: GroupMessage[];
  voiceNotes: Record<string, StoredVoiceBlob>;
  settings: AppSettings;
}

function defaultSettings(): AppSettings {
  return {
    preferredMic: null,
    preferredCamera: null,
    preferredSpeaker: null,
    videoQuality: "auto",
    dataSaver: false,
    runInBackground: false,
    launchAtLogin: false,
    notificationsEnabled: true,
    theme: "system",
    soundEffectsEnabled: true,
  };
}

function defaultState(): PersistedState {
  return {
    secretKeyHex: null,
    nodeId: null,
    pinnedName: null,
    activeRelayId: "default",
    activeRelayUrl: DEFAULT_RELAY_URL,
    relayPresets: [
      {
        id: "default",
        name: "Nafaq Default Relay",
        url: DEFAULT_RELAY_URL,
        authToken: null,
        isDefault: true,
      },
    ],
    contacts: [],
    messages: [],
    callHistory: [],
    groupRooms: [],
    groupMessages: [],
    voiceNotes: {},
    settings: defaultSettings(),
  };
}

function normalizePeerId(id: unknown): string {
  return String(id ?? "").trim().toLowerCase();
}

function toMsTimestamp(value: unknown, fallback = Date.now()): number {
  const n = Number(value);
  if (!Number.isFinite(n) || n <= 0) return fallback;
  return n < 1e12 ? Math.round(n * 1000) : Math.round(n);
}

function randomHex(bytes: number): string {
  const arr = new Uint8Array(bytes);
  if (typeof crypto !== "undefined" && typeof crypto.getRandomValues === "function") {
    crypto.getRandomValues(arr);
  } else {
    for (let i = 0; i < bytes; i++) arr[i] = Math.floor(Math.random() * 256);
  }
  return Array.from(arr, (b) => b.toString(16).padStart(2, "0")).join("");
}

function makeId(prefix = "msg"): string {
  return `${prefix}-${Date.now()}-${randomHex(4)}`;
}

function base64UrlEncode(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  for (let i = 0; i < bytes.length; i++) {
    binary += String.fromCharCode(bytes[i]!);
  }
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function base64UrlDecode(encoded: string): string {
  if (!encoded || !/^[A-Za-z0-9_-]+$/.test(encoded)) {
    throw new Error("Relay setup link is not valid base64");
  }
  const padded = encoded.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (encoded.length % 4)) % 4);
  const binary = atob(padded);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
}

function normalizeRelayUrl(raw: string): string {
  let parsed: URL;
  try {
    parsed = new URL(raw.trim());
  } catch {
    throw new Error("Invalid relay URL");
  }
  if (parsed.protocol !== "https:") {
    throw new Error("Relay URL must use https://");
  }
  if (parsed.username || parsed.password || parsed.search || parsed.hash) {
    throw new Error("Relay URL must not include credentials, query, or fragment");
  }
  const path = parsed.pathname.replace(/\/+$/, "");
  return `${parsed.origin}${path}`;
}

function isDefaultRelayUrl(url: string): boolean {
  return relayHost(url).toLowerCase() === relayHost(DEFAULT_RELAY_URL).toLowerCase();
}

function parseNodeIdStrict(raw: string): string {
  const id = raw.trim().toLowerCase();
  if (!HEX_NODE_ID_RE.test(id)) {
    throw new Error("Invalid node id");
  }
  return id;
}

function trimOptional(value: unknown, maxLen: number): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim().slice(0, maxLen);
  return trimmed.length > 0 ? trimmed : null;
}

let cachedIdbPromise: Promise<IDBDatabase | null> | null = null;

function openIdb(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === "undefined") return Promise.resolve(null);
  if (cachedIdbPromise) return cachedIdbPromise;
  cachedIdbPromise = new Promise((resolve) => {
    try {
      const req = indexedDB.open(DB_NAME, DB_VERSION);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(STORE_KV)) {
          db.createObjectStore(STORE_KV);
        }
      };
      req.onsuccess = () => {
        const db = req.result;
        db.onclose = () => {
          cachedIdbPromise = null;
        };
        db.onversionchange = () => {
          db.close();
          cachedIdbPromise = null;
        };
        resolve(db);
      };
      req.onerror = () => {
        cachedIdbPromise = null;
        resolve(null);
      };
    } catch {
      cachedIdbPromise = null;
      resolve(null);
    }
  });
  return cachedIdbPromise;
}

async function loadPersistedState(): Promise<PersistedState> {
  const db = await openIdb();
  if (!db) return defaultState();
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE_KV, "readonly");
      const req = tx.objectStore(STORE_KV).get("state");
      req.onsuccess = () => {
        const raw = req.result as Partial<PersistedState> | undefined;
        if (!raw) {
          resolve(defaultState());
          return;
        }
        const base = defaultState();
        resolve({
          ...base,
          ...raw,
          settings: { ...base.settings, ...(raw.settings ?? {}) },
        });
      };
      req.onerror = () => resolve(defaultState());
    } catch {
      resolve(defaultState());
    }
  });
}

async function savePersistedState(state: PersistedState): Promise<void> {
  const db = await openIdb();
  if (!db) return;
  return new Promise((resolve) => {
    try {
      const tx = db.transaction(STORE_KV, "readwrite");
      tx.objectStore(STORE_KV).put(JSON.parse(JSON.stringify(state)), "state");
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
    } catch {
      resolve();
    }
  });
}

function normalizeBaseUrl(baseURL: string): string {
  if (!baseURL || baseURL === "/") return "/";
  return baseURL.endsWith("/") ? baseURL : `${baseURL}/`;
}

export interface PwaBackendOptions {
  baseURL?: string;
  /** Disable loading the real Wasm module (used in unit tests). */
  disableWasm?: boolean;
  /** Optional factory for injecting a mock Wasm node in unit tests. */
  wasmNodeFactory?: (onEvent: (json: string) => void) => Promise<WasmNodeLike>;
}

export interface PwaBackend {
  invoke(cmd: string, args?: Record<string, unknown>): Promise<unknown>;
  transformCallback(callback?: (payload: unknown) => void, once?: boolean): number;
  unregisterListener(event: string, eventId: number): void;
  emit(event: string, payload: unknown): void;
  convertFileSrc(filePath: string): string;
  shutdown(): Promise<void>;
}

export function createPwaBackend(options: PwaBackendOptions = {}): PwaBackend {
  const baseURL = normalizeBaseUrl(options.baseURL ?? "/");

  let state: PersistedState = defaultState();
  let stateLoaded = false;
  let loadPromise: Promise<void> | null = null;
  let wasmNode: WasmNodeLike | null = null;
  let wasmStartPromise: Promise<void> | null = null;
  let relayStatus: "starting" | "connecting" | "online" | "degraded" | "offline" = "starting";
  const onlinePeers = new Set<string>();
  const diagnosticLines: string[] = [];

  // Coalescing persistence write queue so concurrent updates serialize cleanly.
  let persistInFlight = false;
  let persistQueued = false;

  // Tauri-compatible callback & event listener registry
  let nextCallbackId = 1;
  const callbacks = new Map<number, { fn: (payload: unknown) => void; once: boolean }>();
  let nextEventId = 1;
  const listeners = new Map<string, Map<number, number>>(); // eventName -> (eventId -> callbackId)

  function log(line: string) {
    const entry = `[${new Date().toISOString()}] [pwa] ${line}`;
    diagnosticLines.push(entry);
    if (diagnosticLines.length > 500) diagnosticLines.shift();
  }

  function emit(event: string, payload: unknown) {
    const subs = listeners.get(event);
    if (!subs) return;
    for (const [eventId, cbId] of Array.from(subs.entries())) {
      const entry = callbacks.get(cbId);
      if (!entry) {
        subs.delete(eventId);
        continue;
      }
      try {
        entry.fn({ event, id: eventId, payload });
      } catch (err) {
        console.warn(`[pwa-bridge] listener error on ${event}:`, err);
      }
      if (entry.once) {
        callbacks.delete(cbId);
        subs.delete(eventId);
      }
    }
  }

  function transformCallback(callback?: (payload: unknown) => void, once = false): number {
    const id = nextCallbackId++;
    if (callback) {
      callbacks.set(id, { fn: callback, once });
    }
    return id;
  }

  function unregisterListener(event: string, eventId: number) {
    const subs = listeners.get(event);
    if (!subs) return;
    const cbId = subs.get(eventId);
    if (cbId !== undefined) {
      callbacks.delete(cbId);
      subs.delete(eventId);
    }
  }

  function findContactName(peerId: string): string | null {
    const lower = normalizePeerId(peerId);
    const contact = state.contacts.find((c) => normalizePeerId(c.node_id) === lower);
    return contact?.display_name ?? null;
  }

  function normalizeGroupMembers(rawMembers: unknown, joinedFallback: number): GroupMember[] {
    if (!Array.isArray(rawMembers)) return [];
    const seen = new Set<string>();
    const result: GroupMember[] = [];
    for (const entry of rawMembers) {
      if (typeof entry === "string") {
        const peerId = normalizePeerId(entry);
        if (!peerId || seen.has(peerId)) continue;
        seen.add(peerId);
        result.push({
          peerId,
          displayName: findContactName(peerId),
          joinedAt: joinedFallback,
        });
      } else if (entry && typeof entry === "object") {
        const obj = entry as Partial<GroupMember>;
        const peerId = normalizePeerId(obj.peerId);
        if (!peerId || seen.has(peerId)) continue;
        seen.add(peerId);
        result.push({
          peerId,
          displayName: obj.displayName ?? findContactName(peerId),
          joinedAt: obj.joinedAt !== undefined ? toMsTimestamp(obj.joinedAt, joinedFallback) : joinedFallback,
          ...(obj.role ? { role: obj.role } : {}),
        });
      }
    }
    return result;
  }

  async function ensureLoaded(): Promise<void> {
    if (stateLoaded) return;
    if (!loadPromise) {
      loadPromise = loadPersistedState().then((loaded) => {
        state = loaded;
        state.settings = { ...defaultSettings(), ...(state.settings ?? {}) };

        // Clean up any accidental blank contacts from earlier schema mismatches
        state.contacts = state.contacts
          .filter((c) => c.node_id && c.node_id.trim().length > 0)
          .map((c) => ({
            ...c,
            node_id: normalizePeerId(c.node_id),
            added_at: toMsTimestamp(c.added_at),
            last_seen: toMsTimestamp(c.last_seen),
            relay_updated_at:
              c.relay_updated_at !== null && c.relay_updated_at !== undefined
                ? toMsTimestamp(c.relay_updated_at)
                : null,
          }));

        // Migrate any earlier second-based timestamps (< 1e12) to milliseconds
        for (const m of state.messages) m.timestamp = toMsTimestamp(m.timestamp);
        for (const g of state.groupMessages) g.timestamp = toMsTimestamp(g.timestamp);
        for (const c of state.callHistory) c.timestamp = toMsTimestamp(c.timestamp);

        if (!state.nodeId && options.disableWasm && !options.wasmNodeFactory) {
          state.secretKeyHex = state.secretKeyHex || randomHex(32);
          state.nodeId = randomHex(32);
        }

        // Migrate legacy group rooms (string[] members, missing createdBy, second-based timestamps)
        const now = Date.now();
        state.groupRooms = (state.groupRooms as unknown[]).map((rawRoom) => {
          const r = rawRoom as Partial<StoredGroupRoom> & { members?: unknown };
          const createdAt = toMsTimestamp(r.createdAt, now);
          const updatedAt = toMsTimestamp(r.updatedAt, createdAt);
          return {
            id: String(r.id || makeId("room")),
            name: String(r.name || "Group"),
            createdBy: normalizePeerId(r.createdBy || state.nodeId || ""),
            createdAt,
            updatedAt,
            members: normalizeGroupMembers(r.members, createdAt),
          };
        });

        stateLoaded = true;
      });
    }
    await loadPromise;
  }

  function persist() {
    if (persistInFlight) {
      persistQueued = true;
      return;
    }
    persistInFlight = true;
    void (async () => {
      try {
        do {
          persistQueued = false;
          await savePersistedState(state);
        } while (persistQueued);
      } finally {
        persistInFlight = false;
      }
    })();
  }

  function isKnownContact(peerId: string): boolean {
    const lower = normalizePeerId(peerId);
    return state.contacts.some((c) => normalizePeerId(c.node_id) === lower && !c.blocked);
  }

  function isBlockedPeer(peerId: string): boolean {
    const lower = normalizePeerId(peerId);
    return state.contacts.some((c) => normalizePeerId(c.node_id) === lower && c.blocked === true);
  }

  function handleWasmEvent(rawJson: string) {
    let ev: Record<string, unknown>;
    try {
      ev = JSON.parse(rawJson) as Record<string, unknown>;
    } catch {
      return;
    }

    const type = String(ev.type || "");
    switch (type) {
      case "node_started": {
        const nodeId = normalizePeerId(ev.node_id);
        if (nodeId) state.nodeId = nodeId;
        relayStatus = "connecting";
        log(`Wasm Iroh node started: ${nodeId.slice(0, 12)}…`);
        emit("relay-status-changed", {
          status: relayStatus,
          node_id: state.nodeId,
          relay_url: state.activeRelayUrl,
          is_custom_relay: state.activeRelayId !== "default",
          ticket_available: false,
        });
        break;
      }
      case "relay_ready": {
        relayStatus = "online";
        log(`Relay ready: ${state.activeRelayUrl}`);
        emit("relay-status-changed", {
          status: "online",
          node_id: state.nodeId,
          relay_url: state.activeRelayUrl,
          is_custom_relay: state.activeRelayId !== "default",
          ticket_available: true,
        });
        break;
      }
      case "dm_connected": {
        const peerId = normalizePeerId(ev.peer_id);
        if (peerId) {
          onlinePeers.add(peerId);
          emit("dm-connected", { peer_id: peerId });
          emit("presence-changed", { peer_id: peerId, online: true });
          emit("peer-connection-status-changed", {
            peer_id: peerId,
            status: "connected",
          });
        }
        break;
      }
      case "dm_disconnected": {
        const peerId = normalizePeerId(ev.peer_id);
        if (peerId) {
          onlinePeers.delete(peerId);
          emit("dm-disconnected", { peer_id: peerId });
          emit("presence-changed", { peer_id: peerId, online: false });
          emit("peer-connection-status-changed", {
            peer_id: peerId,
            status: "disconnected",
          });
        }
        break;
      }
      case "dm_ack_received": {
        const peerId = normalizePeerId(ev.peer_id);
        const id = String(ev.id || "");
        const msg = state.messages.find((m) => m.id === id);
        if (msg) {
          msg.status = "delivered";
          persist();
          emit("dm-status-changed", { id, peer_id: peerId, status: "delivered" });
        }
        break;
      }
      case "dm_received": {
        const peerId = normalizePeerId(ev.peer_id);
        if (!peerId || isBlockedPeer(peerId)) return;
        const wire = (ev.message || {}) as Record<string, unknown>;
        const wireType = String(wire.type || "");
        const now = Date.now();

        if (wireType === "text") {
          const id = String(wire.id || makeId("dm"));
          if (state.messages.some((m) => m.id === id)) return;
          const msg: StoredDmMessage = {
            id,
            peerId,
            direction: "in",
            kind: "text",
            content: String(wire.content || ""),
            replyToId: (wire.reply_to_id as string | null) ?? null,
            replyPreview: (wire.reply_preview as string | null) ?? null,
            status: "delivered",
            timestamp: toMsTimestamp(wire.timestamp, now),
            isRead: false,
            isRequest: !isKnownContact(peerId),
          };
          state.messages.push(msg);
          persist();
          emit("dm-received", { peer_id: peerId, isRequest: msg.isRequest, stored: msg });
        } else if (wireType === "voice_note") {
          if (!isKnownContact(peerId)) return;
          const id = String(wire.id || makeId("voice"));
          if (state.messages.some((m) => m.id === id)) return;
          const dataBase64 = String(wire.data_base64 || "");
          const mime = String(wire.mime || "audio/webm");
          if (dataBase64) {
            state.voiceNotes[id] = { dataBase64, mime };
          }
          const msg: StoredDmMessage = {
            id,
            peerId,
            direction: "in",
            kind: "voice",
            content: "",
            localPath: id,
            voiceDurationMs: Number(wire.duration_ms || 0),
            replyToId: (wire.reply_to_id as string | null) ?? null,
            replyPreview: (wire.reply_preview as string | null) ?? null,
            status: "delivered",
            timestamp: toMsTimestamp(wire.timestamp, now),
            isRead: false,
            isRequest: false,
          };
          state.messages.push(msg);
          persist();
          emit("dm-received", { peer_id: peerId, isRequest: msg.isRequest, stored: msg });
        } else if (wireType === "group_invite") {
          if (!isKnownContact(peerId)) return;
          const roomId = String(wire.room_id || "");
          if (!roomId) return;
          const roomName = String(wire.room_name || "Group").trim() || "Group";
          const inviteTs = toMsTimestamp(wire.timestamp, now);
          const rawMembers = Array.isArray(wire.members) ? wire.members.map(normalizePeerId).filter(Boolean) : [peerId];
          if (state.nodeId && !rawMembers.includes(normalizePeerId(state.nodeId))) {
            rawMembers.push(normalizePeerId(state.nodeId));
          }
          if (!rawMembers.includes(peerId)) rawMembers.push(peerId);
          const uniqueIds = Array.from(new Set(rawMembers));

          const existing = state.groupRooms.find((r) => r.id === roomId);
          if (existing) {
            existing.name = roomName;
            const byId = new Map(existing.members.map((m) => [normalizePeerId(m.peerId), m]));
            existing.members = uniqueIds.map(
              (id) =>
                byId.get(id) ?? {
                  peerId: id,
                  displayName: findContactName(id),
                  joinedAt: inviteTs,
                },
            );
            existing.updatedAt = Math.max(existing.updatedAt, inviteTs, now);
          } else {
            state.groupRooms.push({
              id: roomId,
              name: roomName,
              createdBy: peerId,
              createdAt: inviteTs,
              updatedAt: inviteTs,
              members: uniqueIds.map((id) => ({
                peerId: id,
                displayName: findContactName(id),
                joinedAt: inviteTs,
              })),
            });
          }
          persist();
          const summary = buildGroupRoomSummaries().find((r) => r.id === roomId);
          if (summary) emit("group-room-updated", { room: summary });
        } else if (wireType === "group_text") {
          if (!isKnownContact(peerId)) return;
          const roomId = String(wire.room_id || "");
          if (!roomId) return;
          const id = String(wire.id || makeId("grp"));
          if (state.groupMessages.some((m) => m.id === id)) return;
          const msgTs = toMsTimestamp(wire.timestamp, now);
          const room = state.groupRooms.find((r) => r.id === roomId);
          if (room) room.updatedAt = Math.max(room.updatedAt, msgTs);
          const gmsg: GroupMessage = {
            id,
            roomId,
            senderId: peerId,
            senderName: (wire.sender_name as string | null) ?? findContactName(peerId),
            content: String(wire.content || ""),
            replyToId: (wire.reply_to_id as string | null) ?? null,
            timestamp: msgTs,
          };
          state.groupMessages.push(gmsg);
          persist();
          emit("group-message-received", { room_id: roomId, message: gmsg });
        } else if (wireType === "group_leave") {
          if (!isKnownContact(peerId)) return;
          const roomId = String(wire.room_id || "");
          const room = state.groupRooms.find((r) => r.id === roomId);
          if (room) {
            room.members = room.members.filter((m) => normalizePeerId(m.peerId) !== peerId);
            room.updatedAt = now;
            persist();
            const summary = buildGroupRoomSummaries().find((r) => r.id === roomId);
            if (summary) emit("group-room-updated", { room: summary });
          }
        }
        break;
      }
      case "call_invite_received": {
        const peerId = normalizePeerId(ev.peer_id);
        if (!peerId || isBlockedPeer(peerId) || !isKnownContact(peerId)) return;
        emit("call-invite-received", {
          peer_id: peerId,
          ticket: String(ev.ticket || ""),
        });
        break;
      }
      case "call_decline_received": {
        emit("call-decline-received", { peer_id: normalizePeerId(ev.peer_id) });
        break;
      }
      case "call_cancel_received": {
        emit("call-cancel-received", { peer_id: normalizePeerId(ev.peer_id) });
        break;
      }
      case "error": {
        log(`Wasm error: ${String(ev.message || "unknown")}`);
        break;
      }
    }
  }

  async function restartWasmNode(): Promise<void> {
    if (wasmNode) {
      await wasmNode.shutdown();
      wasmNode = null;
      wasmStartPromise = null;
    }
    await ensureWasmStarted();
  }

  async function ensureWasmStarted(): Promise<void> {
    await ensureLoaded();
    if (wasmNode) return;
    if (options.disableWasm && !options.wasmNodeFactory) return;
    if (wasmStartPromise) {
      await wasmStartPromise;
      return;
    }

    wasmStartPromise = (async () => {
      try {
        if (options.wasmNodeFactory) {
          wasmNode = await options.wasmNodeFactory(handleWasmEvent);
        } else {
          const jsUrl = `${baseURL}wasm/nafaq_wasm.js`;
          const wasmUrl = `${baseURL}wasm/nafaq_wasm_bg.wasm`;
          const mod = (await import(/* @vite-ignore */ jsUrl)) as unknown as WasmModuleLike;
          await mod.default(wasmUrl);
          wasmNode = await mod.NafaqWasmNode.start(
            state.secretKeyHex ?? undefined,
            state.activeRelayUrl,
            handleWasmEvent,
          );
        }
        state.nodeId = normalizePeerId(wasmNode.node_id());
        state.secretKeyHex = wasmNode.secret_key_hex();
        persist();
      } catch (err) {
        relayStatus = "offline";
        log(`Failed to start Wasm Iroh node: ${String(err)}`);
        emit("relay-status-changed", {
          status: "offline",
          node_id: state.nodeId,
          relay_url: state.activeRelayUrl,
          message: String(err),
        });
      }
    })();

    await wasmStartPromise;
  }

  function getPeerRelay(peerId: string): string | undefined {
    const lower = normalizePeerId(peerId);
    const contact = state.contacts.find((c) => normalizePeerId(c.node_id) === lower);
    return contact?.relay_url ?? undefined;
  }

  function buildConversationSummaries() {
    const byPeer = new Map<string, StoredDmMessage[]>();
    for (const msg of state.messages) {
      if (isBlockedPeer(msg.peerId)) continue;
      const key = normalizePeerId(msg.peerId);
      const list = byPeer.get(key) ?? [];
      list.push(msg);
      byPeer.set(key, list);
    }

    const summaries = Array.from(byPeer.entries()).map(([peerId, msgs]) => {
      const sorted = [...msgs].sort((a, b) => a.timestamp - b.timestamp || a.id.localeCompare(b.id));
      const lastMessage = sorted[sorted.length - 1] ?? null;
      const unreadCount = sorted.filter((m) => m.direction === "in" && !m.isRead).length;
      const isRequest = !isKnownContact(peerId) && sorted.some((m) => m.isRequest);
      return { peerId, lastMessage, unreadCount, isRequest };
    });

    return summaries.sort((a, b) => (b.lastMessage?.timestamp ?? 0) - (a.lastMessage?.timestamp ?? 0));
  }

  function buildGroupRoomSummaries(): GroupRoomSummary[] {
    return state.groupRooms
      .map((room): GroupRoomSummary => {
        const msgs = state.groupMessages
          .filter((m) => m.roomId === room.id)
          .sort((a, b) => a.timestamp - b.timestamp || a.id.localeCompare(b.id));
        const last = msgs[msgs.length - 1] ?? null;
        return {
          id: room.id,
          name: room.name,
          createdBy: room.createdBy,
          createdAt: room.createdAt,
          updatedAt: room.updatedAt,
          members: room.members.map((m) => ({
            ...m,
            displayName: m.displayName ?? findContactName(m.peerId),
          })),
          lastMessage: last ? { ...last } : null,
        };
      })
      .sort((a, b) => (b.lastMessage?.timestamp ?? b.updatedAt) - (a.lastMessage?.timestamp ?? a.updatedAt));
  }

  function sendTextMessage(
    peerId: string,
    content: string,
    replyToId: string | null,
    replyPreview: string | null,
    explicitId?: string | null,
  ): StoredDmMessage {
    const now = Date.now();
    const msg: StoredDmMessage = {
      id: explicitId || makeId("dm"),
      peerId,
      direction: "out",
      kind: "text",
      content,
      replyToId,
      replyPreview,
      status: "sending",
      failReason: null,
      timestamp: now,
      isRead: true,
      isRequest: false,
    };
    state.messages.push(msg);
    persist();

    if (wasmNode) {
      const wire = JSON.stringify({
        type: "text",
        id: msg.id,
        content,
        timestamp: now,
        reply_to_id: replyToId,
        reply_preview: replyPreview,
      });
      wasmNode
        .send_dm_json(peerId, getPeerRelay(peerId), wire)
        .then((resJson) => {
          const res = JSON.parse(resJson) as { status?: string };
          msg.status = (res.status === "delivered" ? "delivered" : "sent") as DmStatus;
          persist();
          emit("dm-status-changed", { id: msg.id, peer_id: peerId, status: msg.status });
        })
        .catch((err) => {
          msg.status = "failed";
          msg.failReason = String(err);
          persist();
          emit("dm-status-changed", {
            id: msg.id,
            peer_id: peerId,
            status: "failed",
            reason: msg.failReason,
          });
        });
    } else {
      msg.status = options.disableWasm ? "delivered" : "queued";
      persist();
    }
    return msg;
  }

  async function invoke(cmd: string, args: Record<string, unknown> = {}): Promise<unknown> {
    // Tauri built-in event plugin commands
    if (cmd === "plugin:event|listen") {
      const event = String(args.event || "");
      const handlerId = Number(args.handler || 0);
      const eventId = nextEventId++;
      let subs = listeners.get(event);
      if (!subs) {
        subs = new Map();
        listeners.set(event, subs);
      }
      subs.set(eventId, handlerId);
      return eventId;
    }
    if (cmd === "plugin:event|unlisten") {
      unregisterListener(String(args.event || ""), Number(args.eventId || 0));
      return null;
    }
    if (cmd === "plugin:event|emit") {
      emit(String(args.event || ""), args.payload);
      return null;
    }
    if (cmd === "plugin:os|platform") {
      return "web";
    }
    if (cmd === "plugin:opener|open_url") {
      const url = String(args.url || "");
      if (/^https?:\/\//i.test(url) && typeof window !== "undefined") {
        window.open(url, "_blank", "noopener,noreferrer");
      }
      return null;
    }

    await ensureLoaded();

    switch (cmd) {
      case "get_node_info": {
        void ensureWasmStarted();
        return {
          id: state.nodeId ?? "",
          ticket: null,
          relayStatus: options.disableWasm && !options.wasmNodeFactory ? "online" : relayStatus,
          irohVersion: "1.6-wasm",
          identityStatus: "ready",
          relayUrl: state.activeRelayUrl,
          isCustomRelay: state.activeRelayId !== "default",
          relayRttMs: null,
        };
      }

      case "get_identity_status": {
        void ensureWasmStarted();
        return {
          status: "ready",
          nodeId: state.nodeId,
          expectedNodeId: state.nodeId,
          storageBackend: "indexeddb",
          reason: null,
        };
      }

      case "get_settings":
        return { ...state.settings };

      case "update_settings": {
        const patch = (args.settings && typeof args.settings === "object"
          ? args.settings
          : args) as Partial<AppSettings>;
        const defaults = defaultSettings();
        for (const key of Object.keys(patch) as Array<keyof AppSettings>) {
          if (key in defaults) {
            (state.settings as unknown as Record<string, unknown>)[key] = patch[key];
          }
        }
        persist();
        return { ...state.settings };
      }

      case "get_pinned_name":
        return state.pinnedName;

      case "set_pinned_name": {
        if (args.pinned === false) {
          state.pinnedName = null;
        } else {
          const name = args.name !== undefined && args.name !== null ? String(args.name).trim() : "";
          state.pinnedName = name || null;
        }
        persist();
        return null;
      }

      case "get_share_address": {
        const nodeId = state.nodeId ?? "";
        const isCustomRelay = state.activeRelayId !== "default";
        const activeUrl = state.activeRelayUrl.replace(/\/+$/, "");
        const host = relayHost(activeUrl);
        const share: ShareAddress = {
          address: isCustomRelay && host && nodeId ? `nafaq:${nodeId}@${host}` : nodeId,
          nodeId,
          relayUrl: activeUrl,
          isCustomRelay,
        };
        return share;
      }

      case "parse_contact_address": {
        const raw = String(args.raw ?? args.input ?? "").trim();
        const lower = raw.toLowerCase();
        let rest: string | null = null;
        if (lower.startsWith("nafaq://")) {
          rest = raw.slice("nafaq://".length);
        } else if (lower.startsWith("nafaq:")) {
          rest = raw.slice("nafaq:".length);
        }

        if (rest !== null) {
          const atIdx = rest.indexOf("@");
          if (atIdx < 0) {
            throw new Error("Contact address has no relay host");
          }
          const rawId = rest.slice(0, atIdx);
          const rawHost = rest.slice(atIdx + 1).trim();
          if (!rawHost) {
            throw new Error("Contact address has no relay host");
          }
          const nodeId = parseNodeIdStrict(rawId);
          const fullUrl = rawHost.includes("://") ? rawHost : `https://${rawHost}`;
          const normalized = normalizeRelayUrl(fullUrl);
          const parsed: ParsedContactAddress = {
            nodeId,
            relayUrl: isDefaultRelayUrl(normalized) ? null : normalized,
          };
          return parsed;
        }

        const nodeId = parseNodeIdStrict(raw);
        const parsed: ParsedContactAddress = { nodeId, relayUrl: null };
        return parsed;
      }

      case "export_relay_setup_uri": {
        const id = String(args.id ?? "");
        const includeContact = Boolean(args.includeContact ?? args.include_contact);
        const preset = state.relayPresets.find((p) => p.id === id);
        if (!preset) {
          throw new Error("Unknown relay preset");
        }
        const payload: Record<string, string> = {
          url: normalizeRelayUrl(preset.url),
        };
        if (preset.name) payload.name = preset.name;
        if (preset.authToken) payload.token = preset.authToken;
        if (includeContact) {
          if (state.nodeId) payload.contact_node_id = state.nodeId;
          if (state.pinnedName) payload.contact_name = state.pinnedName;
        }
        return `${RELAY_SETUP_PREFIX}${base64UrlEncode(JSON.stringify(payload))}`;
      }

      case "parse_relay_setup_uri": {
        const uri = String(args.uri ?? "").trim();
        if (uri.length > MAX_SETUP_URI_LEN) {
          throw new Error("Relay setup link too long");
        }
        if (!uri.startsWith(RELAY_SETUP_PREFIX)) {
          throw new Error("Not a nafaq relay setup link");
        }
        const encoded = uri.slice(RELAY_SETUP_PREFIX.length);
        let payload: {
          url?: unknown;
          name?: unknown;
          token?: unknown;
          contact_node_id?: unknown;
          contact_name?: unknown;
        };
        try {
          payload = JSON.parse(base64UrlDecode(encoded)) as typeof payload;
        } catch (err) {
          if (err instanceof Error && err.message.includes("base64")) throw err;
          throw new Error("Relay setup link is malformed");
        }
        if (!payload || typeof payload !== "object" || typeof payload.url !== "string") {
          throw new Error("Relay setup link is malformed");
        }
        const url = normalizeRelayUrl(payload.url);
        const contactNodeId =
          payload.contact_node_id !== undefined && payload.contact_node_id !== null && payload.contact_node_id !== ""
            ? parseNodeIdStrict(String(payload.contact_node_id))
            : null;
        const parsed: ParsedRelaySetup = {
          url,
          name: trimOptional(payload.name, MAX_NAME_LEN),
          authToken: trimOptional(payload.token, MAX_TOKEN_LEN),
          contactNodeId,
          contactName: trimOptional(payload.contact_name, MAX_NAME_LEN),
        };
        return parsed;
      }

      case "export_identity_backup": {
        return JSON.stringify({
          format: "nafaq-pwa-backup-v1",
          nodeId: state.nodeId,
          secretKeyHex: state.secretKeyHex,
          pinnedName: state.pinnedName,
        });
      }

      case "import_identity_backup": {
        const payload = JSON.parse(String(args.backup ?? args.data ?? "{}")) as {
          secretKeyHex?: string;
          nodeId?: string;
          pinnedName?: string | null;
        };
        if (!payload.secretKeyHex || payload.secretKeyHex.length !== 64) {
          throw new Error("Invalid identity backup payload");
        }
        state.secretKeyHex = payload.secretKeyHex;
        state.nodeId = payload.nodeId ? normalizePeerId(payload.nodeId) : state.nodeId;
        if (payload.pinnedName !== undefined) state.pinnedName = payload.pinnedName;
        persist();
        await restartWasmNode();
        emit("identity-changed", { node_id: state.nodeId });
        return state.nodeId ?? "";
      }

      case "reset_identity": {
        if (wasmNode) {
          await wasmNode.shutdown();
          wasmNode = null;
          wasmStartPromise = null;
        }
        state.secretKeyHex = options.disableWasm && !options.wasmNodeFactory ? randomHex(32) : null;
        state.nodeId = options.disableWasm && !options.wasmNodeFactory ? randomHex(32) : null;
        persist();
        await ensureWasmStarted();
        emit("identity-changed", { node_id: state.nodeId });
        return state.nodeId ?? "";
      }

      case "get_relay_config": {
        return {
          activeId: state.activeRelayId,
          activeUrl: state.activeRelayUrl,
          isCustom: state.activeRelayId !== "default",
          presets: state.relayPresets.map((p) => ({
            id: p.id,
            name: p.name,
            url: p.url,
            hasToken: Boolean(p.authToken),
            isDefault: p.isDefault,
          })),
          inCall: false,
          onlineContacts: state.contacts
            .filter((c) => onlinePeers.has(normalizePeerId(c.node_id)))
            .map((c) => ({ nodeId: c.node_id, displayName: c.display_name })),
          offlineContactCount: state.contacts.filter((c) => !onlinePeers.has(normalizePeerId(c.node_id))).length,
        };
      }

      case "probe_relay": {
        const rawUrl = String(args.url ?? "").trim();
        try {
          const parsed = new URL(rawUrl);
          if (parsed.protocol !== "https:") {
            return {
              ok: false,
              normalizedUrl: null,
              tlsOk: false,
              publicHostOk: false,
              protocolVersion: null,
              accessOk: false,
              rttMs: null,
              errorKind: "invalid_url",
              errorMessage: "Relay URL must use https://",
            };
          }
          const t0 = performance.now();
          await fetch(parsed.toString(), { mode: "no-cors" });
          return {
            ok: true,
            normalizedUrl: parsed.origin,
            tlsOk: true,
            publicHostOk: true,
            protocolVersion: "V3",
            accessOk: true,
            rttMs: Math.round(performance.now() - t0),
            errorKind: null,
            errorMessage: null,
          };
        } catch (err) {
          return {
            ok: false,
            normalizedUrl: null,
            tlsOk: false,
            publicHostOk: false,
            protocolVersion: null,
            accessOk: false,
            rttMs: null,
            errorKind: "no_answer",
            errorMessage: String(err),
          };
        }
      }

      case "save_relay_preset": {
        const id = String(args.id || makeId("relay"));
        if (id === "default") {
          throw new Error("Cannot modify the default relay preset");
        }
        const name = String(args.name || "Custom Relay").trim();
        const url = String(args.url || "").trim().replace(/\/+$/, "");
        const authToken = (args.authToken as string | null) ?? null;
        const existing = state.relayPresets.find((p) => p.id === id);
        let activeChanged = false;
        if (existing) {
          if (existing.isDefault) {
            throw new Error("Cannot modify the default relay preset");
          }
          if (state.activeRelayId === id && (existing.url !== url || existing.authToken !== authToken)) {
            state.activeRelayUrl = url;
            activeChanged = true;
          }
          existing.name = name;
          existing.url = url;
          existing.authToken = authToken;
        } else {
          state.relayPresets.push({ id, name, url, authToken, isDefault: false });
        }
        persist();
        if (activeChanged) {
          await restartWasmNode();
        }
        return invoke("get_relay_config");
      }

      case "delete_relay_preset": {
        const id = String(args.id || "");
        if (id === "default") {
          throw new Error("Cannot delete the default relay preset");
        }
        state.relayPresets = state.relayPresets.filter((p) => p.id !== id || p.isDefault);
        let activeChanged = false;
        if (state.activeRelayId === id) {
          state.activeRelayId = "default";
          state.activeRelayUrl = DEFAULT_RELAY_URL;
          activeChanged = true;
        }
        persist();
        if (activeChanged) {
          await restartWasmNode();
        }
        return invoke("get_relay_config");
      }

      case "switch_relay": {
        const id = String(args.id || "default");
        const preset = state.relayPresets.find((p) => p.id === id) ?? state.relayPresets[0]!;
        state.activeRelayId = preset.id;
        state.activeRelayUrl = preset.url;
        persist();
        await restartWasmNode();
        return invoke("get_relay_config");
      }

      case "retry_relay": {
        await restartWasmNode();
        return null;
      }

      // ── Contacts ────────────────────────────────────────────────────────────
      case "get_contacts":
        return [...state.contacts];

      case "get_presence_snapshot": {
        const snapshot: Record<string, boolean> = {};
        for (const peerId of onlinePeers) {
          snapshot[peerId] = true;
        }
        return snapshot;
      }

      case "get_peer_connection_path": {
        const peerId = normalizePeerId(args.peerId ?? args.peer_id);
        if (wasmNode && typeof wasmNode.get_peer_connection_path === "function") {
          try {
            return JSON.parse(wasmNode.get_peer_connection_path(peerId));
          } catch {
            // Fall through to default
          }
        }
        return { peerId, transport: "none", rttMs: null, scope: null };
      }

      case "get_call_connection_paths":
        return [];

      case "add_contact": {
        const contactArg = (args.contact && typeof args.contact === "object"
          ? (args.contact as Record<string, unknown>)
          : args) as Record<string, unknown>;
        const nodeId = normalizePeerId(contactArg.node_id ?? contactArg.nodeId);
        if (!nodeId) {
          throw new Error("Contact Node ID is required");
        }
        const displayName = String(
          contactArg.display_name ?? contactArg.displayName ?? nodeId.slice(0, 8),
        ).trim() || nodeId.slice(0, 8);
        const source = (contactArg.source === "call" ? "call" : "manual") as "call" | "manual";
        const relayUrl = (contactArg.relay_url ?? contactArg.relayUrl ?? null) as string | null;
        const now = Date.now();
        const existing = state.contacts.find((c) => normalizePeerId(c.node_id) === nodeId);
        if (existing) {
          existing.display_name = displayName;
          existing.last_seen = now;
          existing.blocked = false;
          if (relayUrl !== undefined) existing.relay_url = relayUrl;
        } else {
          state.contacts.push({
            node_id: nodeId,
            display_name: displayName,
            added_at: toMsTimestamp(contactArg.added_at, now),
            last_seen: toMsTimestamp(contactArg.last_seen, now),
            source,
            blocked: false,
            relay_url: relayUrl,
            relay_updated_at: relayUrl ? now : null,
          });
        }
        // Promote any pending requests from this peer
        for (const msg of state.messages) {
          if (normalizePeerId(msg.peerId) === nodeId) msg.isRequest = false;
        }
        persist();
        return [...state.contacts];
      }

      case "rename_contact": {
        const nodeId = normalizePeerId(args.nodeId ?? args.node_id);
        const displayName = String(args.displayName ?? args.display_name ?? "").trim();
        const contact = state.contacts.find((c) => normalizePeerId(c.node_id) === nodeId);
        if (contact && displayName) {
          contact.display_name = displayName;
          persist();
        }
        return [...state.contacts];
      }

      case "remove_contact": {
        const nodeId = normalizePeerId(args.nodeId ?? args.node_id);
        state.contacts = state.contacts.filter((c) => normalizePeerId(c.node_id) !== nodeId);
        persist();
        return [...state.contacts];
      }

      case "set_contact_blocked": {
        const nodeId = normalizePeerId(args.nodeId ?? args.node_id);
        const blocked = Boolean(args.blocked);
        const contact = state.contacts.find((c) => normalizePeerId(c.node_id) === nodeId);
        if (contact) {
          contact.blocked = blocked;
        } else if (blocked) {
          const now = Date.now();
          state.contacts.push({
            node_id: nodeId,
            display_name: nodeId.slice(0, 8),
            added_at: now,
            last_seen: now,
            source: "manual",
            blocked: true,
            relay_url: null,
            relay_updated_at: null,
          });
        }
        persist();
        return [...state.contacts];
      }

      case "set_contact_relay": {
        const nodeId = normalizePeerId(args.nodeId ?? args.node_id);
        const relayUrl = (args.relayUrl ?? args.relay_url ?? null) as string | null;
        const contact = state.contacts.find((c) => normalizePeerId(c.node_id) === nodeId);
        if (contact) {
          contact.relay_url = relayUrl;
          contact.relay_updated_at = Date.now();
          persist();
        }
        return [...state.contacts];
      }

      // ── Direct Messages ─────────────────────────────────────────────────────
      case "get_conversations":
        return buildConversationSummaries();

      case "get_dm_messages": {
        const peerId = normalizePeerId(args.peerId ?? args.peer_id);
        const limit = Math.min(Math.max(1, Number(args.limit ?? 200)), 500);
        const beforeTimestamp = args.beforeTimestamp ?? args.before_timestamp;
        const beforeIdRaw = args.beforeId ?? args.before_id;
        const beforeId = beforeIdRaw !== undefined && beforeIdRaw !== null ? String(beforeIdRaw) : null;
        let msgs = state.messages
          .filter((m) => normalizePeerId(m.peerId) === peerId)
          .sort((a, b) => a.timestamp - b.timestamp || a.id.localeCompare(b.id));
        if (beforeTimestamp !== undefined && beforeTimestamp !== null) {
          const cutoff = Number(beforeTimestamp);
          msgs = msgs.filter((m) =>
            m.timestamp < cutoff || (beforeId !== null && m.timestamp === cutoff && m.id < beforeId),
          );
        }
        return msgs.slice(-limit);
      }

      case "search_dm_messages": {
        const rawPeer = args.peerId ?? args.peer_id;
        const peerId = rawPeer ? normalizePeerId(rawPeer) : null;
        const query = String(args.query ?? "").trim().toLowerCase();
        const limit = Math.min(Math.max(1, Number(args.limit ?? 50)), 200);
        if (!query) return [];
        return state.messages
          .map((m, idx) => ({ m, idx }))
          .filter(
            ({ m }) =>
              (!peerId || normalizePeerId(m.peerId) === peerId) &&
              (m.content.toLowerCase().includes(query) ||
                (m.fileName && m.fileName.toLowerCase().includes(query))),
          )
          .sort((a, b) => b.m.timestamp - a.m.timestamp || b.idx - a.idx)
          .slice(0, limit)
          .map(({ m }) => m);
      }

      case "send_dm": {
        const peerId = normalizePeerId(args.peerId ?? args.peer_id);
        const message = (args.message ?? {}) as Record<string, unknown>;
        const msgType = String(message.type ?? "");
        if (msgType === "text") {
          const content = String(message.content ?? "");
          const replyToId = (message.reply_to_id ?? message.replyToId ?? null) as string | null;
          const replyPreview = (message.reply_preview ?? message.replyPreview ?? null) as string | null;
          const explicitId = typeof message.id === "string" && message.id ? message.id : null;
          sendTextMessage(peerId, content, replyToId, replyPreview, explicitId);
          return null;
        }
        if (msgType === "call_invite" || msgType === "call_decline" || msgType === "call_cancel" || msgType === "heartbeat") {
          if (wasmNode && peerId) {
            await wasmNode.send_dm_json(peerId, getPeerRelay(peerId), JSON.stringify(message));
          }
          return null;
        }
        throw new Error("DM message type not allowed from frontend");
      }

      case "send_dm_text": {
        const peerId = normalizePeerId(args.peerId ?? args.peer_id);
        const content = String(args.content ?? "");
        const replyToId = (args.replyToId ?? args.reply_to_id ?? null) as string | null;
        const replyPreview = (args.replyPreview ?? args.reply_preview ?? null) as string | null;
        return sendTextMessage(peerId, content, replyToId, replyPreview);
      }

      case "retry_dm_message": {
        const id = String(args.id ?? args.messageId ?? "");
        const msg = state.messages.find((m) => m.id === id);
        if (!msg) throw new Error("Message not found");
        msg.status = "sending";
        msg.failReason = null;
        persist();
        if (wasmNode) {
          let wire: string;
          if (msg.kind === "voice") {
            const blob = state.voiceNotes[msg.id];
            if (!blob) {
              msg.status = "failed";
              msg.failReason = "Voice note audio missing from browser storage";
              persist();
              emit("dm-status-changed", {
                id: msg.id,
                peer_id: msg.peerId,
                status: "failed",
                reason: msg.failReason,
              });
              return msg;
            }
            const approxSize = Math.floor((blob.dataBase64.length * 3) / 4);
            wire = JSON.stringify({
              type: "voice_note",
              id: msg.id,
              hash: "",
              mime: blob.mime,
              size: approxSize,
              duration_ms: msg.voiceDurationMs ?? 0,
              data_base64: blob.dataBase64,
              timestamp: msg.timestamp,
            });
          } else {
            wire = JSON.stringify({
              type: "text",
              id: msg.id,
              content: msg.content,
              timestamp: msg.timestamp,
              reply_to_id: msg.replyToId,
              reply_preview: msg.replyPreview,
            });
          }
          try {
            const resJson = await wasmNode.send_dm_json(msg.peerId, getPeerRelay(msg.peerId), wire);
            const res = JSON.parse(resJson) as { status?: string };
            msg.status = (res.status === "delivered" ? "delivered" : "sent") as DmStatus;
            persist();
            emit("dm-status-changed", { id: msg.id, peer_id: msg.peerId, status: msg.status });
          } catch (err) {
            msg.status = "failed";
            msg.failReason = String(err);
            persist();
            emit("dm-status-changed", {
              id: msg.id,
              peer_id: msg.peerId,
              status: "failed",
              reason: msg.failReason,
            });
          }
        } else {
          msg.status = options.disableWasm ? "delivered" : "queued";
          persist();
        }
        return msg;
      }

      case "mark_dm_read": {
        const peerId = normalizePeerId(args.peerId ?? args.peer_id);
        for (const m of state.messages) {
          if (normalizePeerId(m.peerId) === peerId && m.direction === "in") {
            m.isRead = true;
          }
        }
        persist();
        return null;
      }

      case "delete_dm_message": {
        const id = String(args.id ?? args.messageId ?? args.message_id ?? "");
        const rawPeer = args.peerId ?? args.peer_id;
        const peerId = rawPeer ? normalizePeerId(rawPeer) : null;
        const before = state.messages.length;
        state.messages = state.messages.filter((m) => {
          if (m.id !== id) return true;
          if (peerId && normalizePeerId(m.peerId) !== peerId) return true;
          return false;
        });
        const deleted = state.messages.length < before;
        if (deleted) {
          delete state.voiceNotes[id];
          persist();
        }
        return deleted;
      }

      case "delete_conversation": {
        const peerId = normalizePeerId(args.peerId ?? args.peer_id);
        const removed = state.messages.filter((m) => normalizePeerId(m.peerId) === peerId);
        state.messages = state.messages.filter((m) => normalizePeerId(m.peerId) !== peerId);
        for (const m of removed) {
          delete state.voiceNotes[m.id];
          if (m.localPath) delete state.voiceNotes[m.localPath];
        }
        persist();
        return null;
      }

      // ── Voice Notes ─────────────────────────────────────────────────────────
      case "send_voice_note": {
        const peerId = normalizePeerId(args.peerId ?? args.peer_id);
        const dataBase64 = String(
          args.audioBase64 ?? args.dataBase64 ?? args.data_base64 ?? "",
        );
        const mime = String(args.mime ?? "audio/webm");
        const durationMs = Number(args.durationMs ?? args.duration_ms ?? 0);
        const now = Date.now();
        const id = makeId("voice");
        state.voiceNotes[id] = { dataBase64, mime };
        const msg: StoredDmMessage = {
          id,
          peerId,
          direction: "out",
          kind: "voice",
          content: "",
          localPath: id,
          voiceDurationMs: durationMs,
          status: wasmNode ? "sending" : options.disableWasm ? "delivered" : "queued",
          timestamp: now,
          isRead: true,
          isRequest: false,
        };
        state.messages.push(msg);
        persist();

        if (wasmNode) {
          const approxSize = Math.floor((dataBase64.length * 3) / 4);
          const wire = JSON.stringify({
            type: "voice_note",
            id,
            hash: "",
            mime,
            size: approxSize,
            duration_ms: durationMs,
            data_base64: dataBase64,
            timestamp: now,
          });
          wasmNode
            .send_dm_json(peerId, getPeerRelay(peerId), wire)
            .then((resJson) => {
              const res = JSON.parse(resJson) as { status?: string };
              msg.status = (res.status === "delivered" ? "delivered" : "sent") as DmStatus;
              persist();
              emit("dm-status-changed", { id, peer_id: peerId, status: msg.status });
            })
            .catch((err) => {
              msg.status = "failed";
              msg.failReason = String(err);
              persist();
              emit("dm-status-changed", {
                id,
                peer_id: peerId,
                status: "failed",
                reason: msg.failReason,
              });
            });
        }
        return msg;
      }

      case "read_voice_note": {
        const localPath = String(args.pathOrId ?? args.localPath ?? args.local_path ?? "");
        const blob = state.voiceNotes[localPath];
        if (!blob) throw new Error("Voice note not found in browser storage");
        return blob;
      }

      // ── Group DMs ───────────────────────────────────────────────────────────
      case "list_group_rooms":
        return buildGroupRoomSummaries();

      case "create_group_room": {
        const name = String(args.name ?? "Group").trim();
        const rawList = args.memberPeerIds ?? args.members;
        const rawMembers = Array.isArray(rawList) ? rawList.map(normalizePeerId).filter(Boolean) : [];
        const selfId = normalizePeerId(state.nodeId);
        const unique = Array.from(new Set(selfId ? [selfId, ...rawMembers] : rawMembers));
        const now = Date.now();
        const room: StoredGroupRoom = {
          id: makeId("room"),
          name,
          createdBy: selfId,
          createdAt: now,
          updatedAt: now,
          members: unique.map((peerId) => ({
            peerId,
            displayName: findContactName(peerId),
            joinedAt: now,
          })),
        };
        state.groupRooms.push(room);
        persist();

        const summary = buildGroupRoomSummaries().find((r) => r.id === room.id)!;
        emit("group-room-updated", { room: summary });

        if (wasmNode) {
          const invite = JSON.stringify({
            type: "group_invite",
            room_id: room.id,
            room_name: room.name,
            members: unique,
            timestamp: now,
          });
          for (const memberId of unique) {
            if (memberId === selfId) continue;
            void wasmNode.send_dm_json(memberId, getPeerRelay(memberId), invite).catch(() => {});
          }
        }
        return summary;
      }

      case "list_group_messages": {
        const roomId = String(args.roomId ?? args.room_id ?? "");
        const limit = Number(args.limit ?? 100);
        const beforeTimestamp = args.beforeTimestamp ?? args.before_timestamp;
        let msgs = state.groupMessages
          .filter((m) => m.roomId === roomId)
          .sort((a, b) => a.timestamp - b.timestamp || a.id.localeCompare(b.id));
        if (beforeTimestamp !== undefined && beforeTimestamp !== null) {
          const cutoff = Number(beforeTimestamp);
          msgs = msgs.filter((m) => m.timestamp < cutoff);
        }
        return msgs.slice(-limit);
      }

      case "send_group_message": {
        const roomId = String(args.roomId ?? args.room_id ?? "");
        const content = String(args.content ?? "");
        const replyToId = (args.replyToId ?? args.reply_to_id ?? null) as string | null;
        const room = state.groupRooms.find((r) => r.id === roomId);
        if (!room) throw new Error("Group room not found");
        const now = Date.now();
        const selfId = normalizePeerId(state.nodeId) || "self";
        const msg: GroupMessage = {
          id: makeId("grp"),
          roomId,
          senderId: selfId,
          senderName: state.pinnedName,
          content,
          replyToId,
          timestamp: now,
        };
        state.groupMessages.push(msg);
        room.updatedAt = now;
        persist();

        if (wasmNode) {
          const wire = JSON.stringify({
            type: "group_text",
            room_id: roomId,
            id: msg.id,
            sender_name: state.pinnedName,
            content,
            timestamp: now,
            reply_to_id: replyToId,
          });
          for (const member of room.members) {
            const memberId = normalizePeerId(member.peerId);
            if (memberId === selfId) continue;
            void wasmNode.send_dm_json(memberId, getPeerRelay(memberId), wire).catch(() => {});
          }
        }
        return msg;
      }

      case "add_group_member": {
        const roomId = String(args.roomId ?? args.room_id ?? "");
        const memberId = normalizePeerId(args.peerId ?? args.memberId ?? args.member_id);
        const room = state.groupRooms.find((r) => r.id === roomId);
        if (!room) throw new Error("Group room not found");
        const now = Date.now();
        const selfId = normalizePeerId(state.nodeId);
        if (memberId && !room.members.some((m) => normalizePeerId(m.peerId) === memberId)) {
          room.members.push({
            peerId: memberId,
            displayName: findContactName(memberId),
            joinedAt: now,
          });
          room.updatedAt = now;
          persist();
        }
        const summary = buildGroupRoomSummaries().find((r) => r.id === room.id)!;
        emit("group-room-updated", { room: summary });

        if (wasmNode) {
          const allMemberIds = room.members.map((m) => normalizePeerId(m.peerId));
          const invite = JSON.stringify({
            type: "group_invite",
            room_id: room.id,
            room_name: room.name,
            members: allMemberIds,
            timestamp: now,
          });
          for (const id of allMemberIds) {
            if (id === selfId) continue;
            void wasmNode.send_dm_json(id, getPeerRelay(id), invite).catch(() => {});
          }
        }
        return summary;
      }

      case "leave_group_room": {
        const roomId = String(args.roomId ?? args.room_id ?? "");
        const room = state.groupRooms.find((r) => r.id === roomId);
        const selfId = normalizePeerId(state.nodeId);
        if (room && wasmNode) {
          const leave = JSON.stringify({ type: "group_leave", room_id: roomId });
          for (const member of room.members) {
            const memberId = normalizePeerId(member.peerId);
            if (memberId === selfId) continue;
            void wasmNode.send_dm_json(memberId, getPeerRelay(memberId), leave).catch(() => {});
          }
        }
        state.groupRooms = state.groupRooms.filter((r) => r.id !== roomId);
        state.groupMessages = state.groupMessages.filter((m) => m.roomId !== roomId);
        persist();
        return null;
      }

      // ── Call History & Signaling ────────────────────────────────────────────
      case "list_call_history": {
        const rawPeer = args.peerId ?? args.peer_id;
        const peerId = rawPeer ? normalizePeerId(rawPeer) : null;
        const limit = Math.min(Math.max(1, Number(args.limit ?? 100)), 500);
        const filtered = peerId
          ? state.callHistory.filter((c) => normalizePeerId(c.peerId) === peerId)
          : state.callHistory;
        return [...filtered]
          .sort((a, b) => b.timestamp - a.timestamp)
          .slice(0, limit);
      }

      case "record_call_event": {
        const entry: CallHistoryEntry = {
          id: makeId("call"),
          peerId: normalizePeerId(args.peerId ?? args.peer_id),
          direction: args.direction === "in" ? "in" : "out",
          status: (args.status as CallHistoryEntry["status"]) ?? "answered",
          video: Boolean(args.video),
          durationSecs: Number(args.durationSecs ?? args.duration_secs ?? 0),
          timestamp: toMsTimestamp(args.timestamp, Date.now()),
        };
        state.callHistory.push(entry);
        persist();
        return entry;
      }

      case "send_call_decline": {
        const peerId = normalizePeerId(args.peerId ?? args.peer_id);
        if (wasmNode && peerId) {
          void wasmNode.send_dm_json(peerId, getPeerRelay(peerId), JSON.stringify({ type: "call_decline" })).catch(() => {});
        }
        return null;
      }

      case "cancel_call": {
        const peerId = normalizePeerId(args.peerId ?? args.peer_id);
        if (wasmNode && peerId) {
          void wasmNode.send_dm_json(peerId, getPeerRelay(peerId), JSON.stringify({ type: "call_cancel" })).catch(() => {});
        }
        return null;
      }

      // ── Misc / Native-only fallbacks ────────────────────────────────────────
      case "connect_dm":
      case "set_app_foreground":
      case "frontend_log":
      case "end_call":
      case "leave_call_session":
      case "destroy_codecs":
        if (cmd === "frontend_log") log(String(args.message ?? ""));
        return null;

      case "read_diagnostic_log":
        return diagnosticLines.join("\n") || "Nafaq PWA (browser mode) — no errors recorded.";

      case "dev_tour_enabled":
        return false;

      case "dev_autojoin_ticket":
        return null;

      case "create_call":
      case "join_call":
      case "init_codecs":
      case "get_media_ws_info":
        throw new Error(
          "Live A/V calls require the native Nafaq app (macOS, Windows, Linux, or Android). Messaging, voice notes, and group chats work directly in the Web App (PWA).",
        );

      default:
        log(`Unhandled command in PWA mode: ${cmd}`);
        return null;
    }
  }

  return {
    invoke,
    transformCallback,
    unregisterListener,
    emit,
    convertFileSrc(filePath: string) {
      return filePath;
    },
    async shutdown() {
      if (wasmNode) {
        await wasmNode.shutdown();
        wasmNode = null;
      }
    },
  };
}
