import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { ref } from "vue";
import { onIdentityChanged, useNodeRuntime } from "./useNodeRuntime";

const onlineStatus = ref<Record<string, boolean>>({});
const dmOnlineStatus = ref<Record<string, boolean>>({});
let listenersPromise: Promise<void> | null = null;
let snapshotPromise: Promise<void> | null = null;
let snapshotToken = 0;
let unlisten: UnlistenFn | null = null;
let unlistenDmConnected: UnlistenFn | null = null;
let unlistenDmDisconnected: UnlistenFn | null = null;
let runtime: ReturnType<typeof useNodeRuntime> | null = null;

function nodeRuntime() {
  runtime ??= useNodeRuntime();
  return runtime;
}

interface PresenceChangedPayload {
  peer_id: string;
  online: boolean;
}

function destroyListeners() {
  unlisten?.();
  unlisten = null;
  unlistenDmConnected?.();
  unlistenDmConnected = null;
  unlistenDmDisconnected?.();
  unlistenDmDisconnected = null;
  listenersPromise = null;
}

function ensureListeners(): Promise<void> {
  listenersPromise ??= (async () => {
    try {
      unlisten ??= await listen<PresenceChangedPayload>("presence-changed", (event) => {
        const { peer_id, online } = event.payload;
        if (onlineStatus.value[peer_id] === online) return;
        onlineStatus.value = { ...onlineStatus.value, [peer_id]: online };
      });
      unlistenDmConnected ??= await listen<{ peer_id?: string }>("dm-connected", (event) => {
        const peerId = event.payload?.peer_id;
        if (!peerId || dmOnlineStatus.value[peerId] === true) return;
        dmOnlineStatus.value = { ...dmOnlineStatus.value, [peerId]: true };
      });
      unlistenDmDisconnected ??= await listen<{ peer_id?: string }>("dm-disconnected", (event) => {
        const peerId = event.payload?.peer_id;
        if (!peerId || !dmOnlineStatus.value[peerId]) return;
        const next = { ...dmOnlineStatus.value };
        delete next[peerId];
        dmOnlineStatus.value = next;
      });
    } catch (err) {
      console.warn("[presence] listener init failed:", err);
      destroyListeners();
      throw err;
    }
  })();
  return listenersPromise;
}

function loadSnapshot(): Promise<void> {
  snapshotPromise ??= (async () => {
    const token = ++snapshotToken;
    try {
      const snapshot = await invoke<Record<string, boolean>>("get_presence_snapshot");
      if (token !== snapshotToken) return;
      onlineStatus.value = { ...snapshot, ...onlineStatus.value };
    } catch (err) {
      console.warn("[presence] get_presence_snapshot failed:", err);
      if (token === snapshotToken) snapshotPromise = null;
    }
  })();
  return snapshotPromise;
}

// Listen first, then snapshot: an event racing the snapshot is never lost, and
// the snapshot only fills peers no event has reported yet (events win). A
// failed snapshot is retried by the next usePresence() call; the listeners stay.
function ensureBootstrap(): Promise<void> {
  return ensureListeners().then(loadSnapshot, () => {});
}

// A new identity tracks a different contact set: drop the old snapshot.
const offIdentityChanged = onIdentityChanged(() => {
  snapshotToken += 1;
  onlineStatus.value = {};
  dmOnlineStatus.value = {};
  snapshotPromise = null;
  void ensureBootstrap();
});

export function usePresence() {
  void ensureBootstrap();

  // A live call or DM connection confirms the peer is online (crucial for
  // browser/PWA peers that speak nafaq/dm/1 without iroh-gossip), while a
  // disconnect defers back to gossip presence.
  function isOnline(nodeId: string): boolean {
    return nodeRuntime().peerConnectionStatuses.value[nodeId] === "connected"
      || (dmOnlineStatus.value[nodeId] ?? false)
      || (onlineStatus.value[nodeId] ?? false);
  }

  return { onlineStatus, isOnline };
}

if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    offIdentityChanged();
    snapshotToken += 1;
    destroyListeners();
    snapshotPromise = null;
    onlineStatus.value = {};
    dmOnlineStatus.value = {};
  });
}
