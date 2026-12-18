import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ref } from "vue";

export type RelayStatus = "starting" | "connecting" | "online" | "degraded" | "offline";
export type PeerConnectionStatus = "idle" | "connecting" | "connected" | "suspect" | "reconnecting" | "disconnected" | "failed";
export type IdentityStatus = "loading" | "ready" | "needs_recovery";

// get_node_info returns a camelCase struct (commands.rs NodeInfo); the events
// below are messages.rs `Event` variants, whose fields stay snake_case.
interface NodeInfoResponse {
  id: string;
  ticket?: string | null;
  relayStatus?: RelayStatus;
  irohVersion?: string;
  identityStatus?: string;
  relayUrl?: string;
  isCustomRelay?: boolean;
  relayRttMs?: number | null;
}

// commands.rs IdentityStatusResponse (camelCase; status is snake_case).
interface IdentityStatusResponse {
  status: string;
  nodeId?: string | null;
  expectedNodeId?: string | null;
  storageBackend?: string | null;
  reason?: string | null;
}

interface RelayStatusChangedPayload {
  status?: RelayStatus;
  node_id?: string;
  ticket_available?: boolean;
  message?: string | null;
  relay_url?: string;
  is_custom_relay?: boolean;
  rtt_ms?: number | null;
}

interface TicketRefreshedPayload {
  ticket?: string | null;
}

interface PeerConnectionStatusChangedPayload {
  peer_id?: string;
  status?: PeerConnectionStatus;
}

const nodeId = ref<string | null>(null);
const relayStatus = ref<RelayStatus>("starting");
const ticket = ref<string | null>(null);
const nodeError = ref<string | null>(null);
const peerConnectionStatuses = ref<Record<string, PeerConnectionStatus>>({});
const identityStatus = ref<IdentityStatus>("loading");
const identityReason = ref<string | null>(null);
const expectedNodeId = ref<string | null>(null);
const storageBackend = ref<string | null>(null);
const irohVersion = ref<string | null>(null);
const relayUrl = ref<string | null>(null);
const isCustomRelay = ref(false);
const relayRttMs = ref<number | null>(null);

// Composables holding per-identity data (contacts, DMs, presence) register
// here so an identity import/reset reloads them against the new node.
const identityChangeHandlers = new Set<() => void | Promise<void>>();

export function onIdentityChanged(handler: () => void | Promise<void>): () => void {
  identityChangeHandlers.add(handler);
  return () => identityChangeHandlers.delete(handler);
}

let initPromise: Promise<void> | null = null;
// Per-field event counters: the get_node_info snapshot only overwrites a
// field no event has touched since the snapshot was requested.
let ticketRev = 0;
let statusRev = 0;
let unlisteners: Array<() => void> = [];

function normalizeRelayStatus(value: unknown): RelayStatus | null {
  if (
    value === "starting" ||
    value === "connecting" ||
    value === "online" ||
    value === "degraded" ||
    value === "offline"
  ) {
    return value;
  }
  return null;
}

function normalizePeerStatus(value: unknown): PeerConnectionStatus | null {
  if (
    value === "idle" ||
    value === "connecting" ||
    value === "connected" ||
    value === "suspect" ||
    value === "reconnecting" ||
    value === "disconnected" ||
    value === "failed"
  ) {
    return value;
  }
  return null;
}

function applyRelayStatus(payload: RelayStatusChangedPayload) {
  const status = normalizeRelayStatus(payload.status);
  if (status) {
    statusRev += 1;
    relayStatus.value = status;
    // "connecting" is transient, not an error; only degraded/offline carry one.
    nodeError.value = status === "degraded" || status === "offline" ? payload.message ?? null : null;
  }
  if (typeof payload.relay_url === "string" && payload.relay_url) {
    relayUrl.value = payload.relay_url;
    isCustomRelay.value = payload.is_custom_relay === true;
    relayRttMs.value = payload.rtt_ms ?? null;
  }

  if (typeof payload.node_id === "string" && payload.node_id.length > 0) {
    nodeId.value = payload.node_id;
  }

  if (payload.ticket_available === false || (status !== null && status !== "online")) {
    ticketRev += 1;
    ticket.value = null;
  }
}

function normalizeIdentityStatus(value: unknown): IdentityStatus | null {
  return value === "ready" || value === "needs_recovery" ? value : null;
}

function applyIdentity(info: IdentityStatusResponse) {
  identityStatus.value = normalizeIdentityStatus(info.status) ?? identityStatus.value;
  identityReason.value = info.reason ?? null;
  expectedNodeId.value = info.expectedNodeId ?? null;
  storageBackend.value = info.storageBackend ?? null;
}

function prunePeerStatus(peerId: string) {
  if (!(peerId in peerConnectionStatuses.value)) return;
  const { [peerId]: _gone, ...rest } = peerConnectionStatuses.value;
  peerConnectionStatuses.value = rest;
}

function applyTicket(payload: TicketRefreshedPayload) {
  if (typeof payload.ticket === "string" && payload.ticket.length > 0) {
    ticketRev += 1;
    ticket.value = payload.ticket;
    nodeError.value = null;
  }
}

// Snapshot of identity + node state. Fields an event touched since the
// request went out keep the event's (newer) value.
async function refreshSnapshot(): Promise<void> {
  const snapshotTicketRev = ticketRev;
  const snapshotStatusRev = statusRev;
  const [identity, info] = await Promise.all([
    invoke<IdentityStatusResponse>("get_identity_status"),
    invoke<NodeInfoResponse>("get_node_info"),
  ]);
  applyIdentity(identity);
  if (typeof info.irohVersion === "string" && info.irohVersion) irohVersion.value = info.irohVersion;

  // In recovery mode get_node_info reports the expected (not running) id.
  if (identityStatus.value === "ready" && typeof info.id === "string" && info.id.length > 0) {
    nodeId.value = info.id;
  } else if (identityStatus.value === "needs_recovery") {
    nodeId.value = null;
  }
  if (statusRev === snapshotStatusRev) {
    relayStatus.value = normalizeRelayStatus(info.relayStatus) ?? relayStatus.value;
    nodeError.value = null;
    if (info.relayUrl) relayUrl.value = info.relayUrl;
    isCustomRelay.value = info.isCustomRelay === true;
    relayRttMs.value = info.relayRttMs ?? null;
  }
  if (ticketRev === snapshotTicketRev) {
    ticket.value = info.ticket ?? null;
  }
}

async function init(): Promise<void> {
  initPromise ??= (async () => {
    try {
      // All listeners are live before the snapshot is requested, so anything
      // emitted meanwhile is either in the snapshot or seen as an event.
      // allSettled so a partial failure can still release the ones that did
      // register (the catch below unlistens everything in `unlisteners`).
      const registered = await Promise.allSettled([
        listen<RelayStatusChangedPayload>("relay-status-changed", (event) => {
          applyRelayStatus(event.payload ?? {});
        }),
        listen<TicketRefreshedPayload>("ticket-refreshed", (event) => {
          applyTicket(event.payload ?? {});
        }),
        listen<PeerConnectionStatusChangedPayload>("peer-connection-status-changed", (event) => {
          const peerId = event.payload?.peer_id;
          const status = normalizePeerStatus(event.payload?.status);
          if (peerId && status) {
            peerConnectionStatuses.value = { ...peerConnectionStatuses.value, [peerId]: status };
          }
        }),
        // A departed peer's last status (often "connected") would otherwise
        // keep usePresence().isOnline() true forever.
        listen<{ peer_id?: string } | string>("peer-disconnected", (event) => {
          const peerId = typeof event.payload === "string" ? event.payload : event.payload?.peer_id;
          if (peerId) prunePeerStatus(peerId);
        }),
      ]);
      for (const result of registered) {
        if (result.status === "fulfilled") unlisteners.push(result.value);
      }
      const failed = registered.find(result => result.status === "rejected");
      if (failed) throw (failed as PromiseRejectedResult).reason;

      await refreshSnapshot();
    } catch (error) {
      nodeError.value = `Could not load node runtime: ${error}`;
      relayStatus.value = "offline";
      // Allow a later call to retry instead of permanently caching the failure.
      for (const unlisten of unlisteners.splice(0)) unlisten();
      initPromise = null;
    }
  })();

  return initPromise;
}

async function retryRelay(): Promise<void> {
  await invoke("retry_relay");
}

async function exportIdentityBackup(passphrase: string): Promise<string> {
  return await invoke<string>("export_identity_backup", { passphrase });
}

// Both restart the node live under the new key: drop everything tied to the
// old identity, re-snapshot, then let dependants reload.
async function afterIdentityChange(newNodeId: string) {
  ticketRev += 1;
  statusRev += 1;
  ticket.value = null;
  relayStatus.value = "connecting";
  peerConnectionStatuses.value = {};
  if (newNodeId) nodeId.value = newNodeId;
  let refreshed = false;
  try {
    await refreshSnapshot();
    refreshed = true;
  } catch (error) {
    console.warn("[node] snapshot after identity change failed:", error);
  }
  if (refreshed && identityStatus.value === "loading") {
    identityStatus.value = "ready";
  }
  await Promise.allSettled([...identityChangeHandlers].map(handler => handler()));
}

async function importIdentityBackup(backup: string, passphrase: string): Promise<string> {
  const id = await invoke<string>("import_identity_backup", { backup: backup.trim(), passphrase });
  await afterIdentityChange(id);
  return id;
}

async function resetIdentity(): Promise<string> {
  const id = await invoke<string>("reset_identity");
  await afterIdentityChange(id);
  return id;
}

// Mobile backgrounding: pause presence gossip while hidden.
async function setAppForeground(foreground: boolean): Promise<void> {
  try {
    await invoke("set_app_foreground", { foreground });
  } catch (error) {
    console.warn("[node] set_app_foreground failed:", error);
  }
}

if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    for (const unlisten of unlisteners.splice(0)) unlisten();
    initPromise = null;
  });
}

export function useNodeRuntime() {
  if (import.meta.client) void init();

  return {
    nodeId,
    relayStatus,
    ticket,
    // Alias kept for useCall/settings, which expose it as the share ticket.
    nodeError,
    peerConnectionStatuses,
    identityStatus,
    identityReason,
    expectedNodeId,
    storageBackend,
    irohVersion,
    relayUrl,
    isCustomRelay,
    relayRttMs,
    init,
    retryRelay,
    exportIdentityBackup,
    importIdentityBackup,
    resetIdentity,
    setAppForeground,
  };
}
