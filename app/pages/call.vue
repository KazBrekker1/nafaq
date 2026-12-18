<script setup lang="ts">
import { useElementSize, useEventListener, useIntervalFn, useMediaQuery, useTimeoutFn, useWakeLock } from "@vueuse/core";
import { invoke } from "@tauri-apps/api/core";
import { platform } from "@tauri-apps/plugin-os";
import { useNodeRuntime } from "~/composables/useNodeRuntime";
import type { AndroidAudioRoute } from "~/utils/androidBridge";
import { avatarLetter, truncateNodeId } from "~/utils/format";
import { waitForMediaWsOpen } from "~/composables/media/mediaWs";
import type { VideoLayerChoice } from "~/composables/media/shared";
import { quantise, type NafaqMarkState } from "~/utils/nafaqMark";

const MEDIA_WS_WARN_AFTER_MS = 8000;

const route = useRoute();
const call = useCall();
const media = useMedia();
const chat = useChat();
const transport = useMediaTransport();
const { peerConnectionStatuses } = useNodeRuntime();
const { playPeerConnected, playPeerLeft, playMessageReceived } = useNotificationSounds();
const { starFromCall, contacts, displayName: contactName } = useContacts();
const { request: requestWakeLock, release: releaseWakeLock } = useWakeLock();
const toast = useToast();

watch(call.lastDisconnectedPeer, (left) => {
  if (left) toast.add({ title: `${left.name} left the call`, icon: "i-lucide-log-out", duration: 3000 });
});

// What a peer said their name is, else our contact name, else a short id.
function peerLabel(peerId: string): string {
  return call.peerNames.value[peerId] || contactName(peerId);
}

const starredPeers = ref<Set<string>>(new Set());

async function handleStar(peerId: string) {
  if (isPeerStarred(peerId)) return;
  try {
    await starFromCall(peerId, peerLabel(peerId));
    starredPeers.value = new Set([...starredPeers.value, peerId]);
  } catch (e) {
    toast.add({ title: "Could not save contact", description: String(e), color: "error" });
  }
}

function isPeerStarred(peerId: string): boolean {
  return starredPeers.value.has(peerId) || contacts.value.some(c => c.node_id === peerId && !c.blocked);
}

// Brief connectivity blips ("suspect") get a subtle tint so they don't alarm;
// "reconnecting" gets a full-tile overlay, and "failed"/"disconnected" one
// with Retry / Hang up.
function isPeerSuspect(peerId: string): boolean {
  return peerConnectionStatuses.value[peerId] === "suspect";
}

function isPeerTroubled(peerId: string): boolean {
  const status = peerConnectionStatuses.value[peerId];
  return status === "suspect" || status === "reconnecting" || status === "failed" || status === "disconnected";
}

async function retryPeer() {
  try {
    await call.retryConnection();
  } catch (e) {
    toast.add({ title: "Couldn't reconnect", description: String(e), color: "error" });
  }
}

const chatOpen = ref(false);
const shareModalOpen = ref(false);
const inviteModalOpen = ref(false);
const unreadCount = ref(0);
const callDuration = ref("0:00");
const localVideoEl = useTemplateRef<HTMLVideoElement>("local-video");
const lobbyVideoEl = useTemplateRef<HTMLVideoElement>("lobby-video");
const fullscreenTarget = useTemplateRef<HTMLElement>("fullscreen-target");
// md–lg: the chat panel overlays the stage and stops above the dock row.
const dockRow = useTemplateRef<HTMLElement>("dock-row");
const { height: dockRowHeight } = useElementSize(dockRow, undefined, { box: "border-box" });
const isFullscreen = ref(false);
const selfViewCollapsed = ref(false);
let cleaned = false;

// Call timer: started once the media pipeline is up, paused by cleanup() and
// disposed with the page.
let callStartedAt = 0;
const { resume: startDurationTimer, pause: stopDurationTimer } = useIntervalFn(() => {
  const elapsed = Math.floor((Date.now() - callStartedAt) / 1000);
  const mins = Math.floor(elapsed / 60);
  const secs = elapsed % 60;
  callDuration.value = `${mins}:${secs.toString().padStart(2, "0")}`;
}, 1000, { immediate: false });

const isLobby = computed(() => call.state.value !== "connected");

// ── Per-peer connection path (Direct UDP vs Relay + RTT) ─────────────
interface PeerConnectionPath {
  peerId: string;
  transport: "direct" | "relay" | "none";
  rttMs: number | null;
  scope: "call" | "dm" | null;
}

const callPeerPaths = ref<Record<string, PeerConnectionPath>>({});

async function refreshCallPaths() {
  if (isLobby.value || call.peers.value.length === 0) {
    callPeerPaths.value = {};
    return;
  }
  try {
    const list = await invoke<PeerConnectionPath[]>("get_call_connection_paths");
    const next: Record<string, PeerConnectionPath> = {};
    for (const item of list) {
      next[item.peerId] = item;
    }
    callPeerPaths.value = next;
  } catch {
    // Best-effort readout
  }
}

useIntervalFn(() => {
  if (!isLobby.value) void refreshCallPaths();
}, 2000);

watch([isLobby, () => call.peers.value.length], ([lobby]) => {
  if (!lobby) void refreshCallPaths();
  else callPeerPaths.value = {};
}, { immediate: true });

const primaryCallPath = computed<PeerConnectionPath | null>(() => {
  const peers = call.peers.value;
  if (peers.length === 1) {
    return callPeerPaths.value[peers[0]!] ?? null;
  }
  if (peers.length > 1) {
    const known = peers.map(p => callPeerPaths.value[p]).filter((p): p is PeerConnectionPath => Boolean(p && p.transport !== "none"));
    if (known.length === 0) return null;
    const allDirect = known.every(p => p.transport === "direct");
    const rtts = known.map(p => p.rttMs).filter((r): r is number => typeof r === "number" && r > 0);
    const maxRtt = rtts.length > 0 ? Math.max(...rtts) : null;
    return {
      peerId: "",
      transport: allDirect ? "direct" : "relay",
      rttMs: maxRtt,
      scope: "call",
    };
  }
  return null;
});

// ── Lobby readouts (display only) ────────────────────────────────────
// Ring/wait time since the lobby opened, for the seven-segment readout.
const lobbyStartedAt = Date.now();
const lobbyElapsed = ref("00:00");
const { pause: pauseLobbyTimer } = useIntervalFn(() => {
  if (!isLobby.value) {
    pauseLobbyTimer();
    return;
  }
  const elapsed = Math.floor((Date.now() - lobbyStartedAt) / 1000);
  lobbyElapsed.value = `${String(Math.floor(elapsed / 60) % 100).padStart(2, "0")}:${String(elapsed % 60).padStart(2, "0")}`;
}, 1000);
watch(isLobby, (lobby) => {
  if (!lobby) pauseLobbyTimer();
}, { immediate: true });

const lobbyStatus = computed(() => {
  if (call.state.value === "joining") return "CONNECTING";
  if (call.state.value === "creating") return "STARTING";
  return directCallee.value ? "CALLING" : "WAITING";
});

// 1:1 ring (we invited one contact over DM) vs. an open group call whose
// ticket is shared by hand.
const directCallee = computed(() => call.invitedPeerId.value);
const calleeIsContact = computed(() => contacts.value.some(c => c.node_id === directCallee.value && !c.blocked));

// The lobby's one mark (motion study G2): large in the 1:1 callee box, else
// small in the status LCD. A group call waiting for someone to join shows
// relay-online: it settles once ("the line is open") and then rests.
const lobbyMark = computed((): NafaqMarkState => {
  switch (call.state.value) {
    case "creating": return "loading";
    case "joining": return "call-connecting";
    default: return directCallee.value ? "call-outgoing" : "relay-online";
  }
});

// ── In-call header mark: you ─────────────────────────────────────────
// Muted, speaking (the mic level as a meter) or in call (one heartbeat dip
// every 4 s). Speaking starts at meter level 2, above room noise, and holds
// 1.2 s past the last loud frame so word gaps don't flip it back and forth.
const micLoud = computed(() => !media.audioMuted.value && quantise("call-speaking", media.micLevel.value) >= 2);
const selfSpeaking = ref(false);
const { start: holdSpeaking, stop: cancelSpeakingHold } = useTimeoutFn(() => {
  selfSpeaking.value = false;
}, 1200, { immediate: false });
watch(micLoud, (loud) => {
  if (loud) {
    cancelSpeakingHold();
    selfSpeaking.value = true;
  } else if (selfSpeaking.value) {
    holdSpeaking();
  }
});
const selfMark = computed((): NafaqMarkState => {
  if (media.audioMuted.value) return "call-muted";
  return selfSpeaking.value ? "call-speaking" : "call-active";
});

function shortId(id: string) {
  return truncateNodeId(id).replace("...", "…").toUpperCase();
}

// The call ticket (from create_call or the one we joined with), never the
// node's raw endpoint ticket, which join_call can't use.
const callTicket = computed(() => call.ticket.value);

const isMobile = (() => {
  try {
    const os = platform();
    return os === "android" || os === "ios";
  } catch {
    return /android|iphone|ipad|ipod/i.test(navigator.userAgent);
  }
})();

// ── Video layer subscriptions ────────────────────────────────────────
// Off-screen tiles (or a hidden app) receive no video. A 1:1 call gets the
// High layer; a group call gets High for one spotlight (the pinned peer,
// else the active speaker) and the Low thumbnail for everyone else.
const offscreenPeers = ref(new Set<string>());
const pageHidden = ref(document.hidden);
const pinnedPeer = ref<string | null>(null);
const isGroupCall = computed(() => call.peers.value.length >= 2);
// Pinned in a group call: that tile large, the others in a strip below.
const spotlightLayout = computed(() => isGroupCall.value && pinnedPeer.value !== null);

const desiredVideoLayers = computed(() => {
  const peers = call.peers.value;
  const spotlight = isGroupCall.value ? (pinnedPeer.value ?? transport.activeSpeaker.value) : null;
  const layers: Record<string, VideoLayerChoice> = {};
  for (const peer of peers) {
    if (pageHidden.value || offscreenPeers.value.has(peer)) layers[peer] = "none";
    else layers[peer] = !isGroupCall.value || peer === spotlight ? "high" : "low";
  }
  return layers;
});

watch(desiredVideoLayers, (layers) => {
  if (cleaned) return;
  for (const [peer, layer] of Object.entries(layers)) void transport.setPeerVideoLayer(peer, layer);
}, { immediate: true });

function onTileClick(peerId: string, event: MouseEvent) {
  if (!isGroupCall.value || (event.target as HTMLElement).closest("button")) return;
  pinnedPeer.value = pinnedPeer.value === peerId ? null : peerId;
}

function onTileKeydown(peerId: string, event: KeyboardEvent) {
  if (!isGroupCall.value || (event.target as HTMLElement).closest("button")) return;
  pinnedPeer.value = pinnedPeer.value === peerId ? null : peerId;
}

function tileStyle(peerId: string) {
  return spotlightLayout.value && pinnedPeer.value === peerId ? { gridColumn: "1 / -1", order: -1 } : undefined;
}

// Portrait phones stack two tiles instead of squeezing them side by side.
const isSmUp = useMediaQuery("(min-width: 640px)");
const gridLayout = computed(() => {
  const count = call.peers.value.length;
  if (count <= 1) return { cols: 1, rows: 1 };
  if (count === 2) return isSmUp.value ? { cols: 2, rows: 1 } : { cols: 1, rows: 2 };
  if (count <= 4) return { cols: 2, rows: 2 };
  const cols = isSmUp.value ? 3 : 2;
  return { cols, rows: Math.ceil(count / cols) };
});
const gridStyle = computed(() => {
  if (spotlightLayout.value) {
    return {
      gridTemplateColumns: `repeat(${call.peers.value.length - 1}, minmax(0, 1fr))`,
      gridTemplateRows: "minmax(0, 1fr) minmax(0, 22%)",
    };
  }
  return {
    gridTemplateColumns: `repeat(${gridLayout.value.cols}, minmax(0, 1fr))`,
    gridTemplateRows: `repeat(${gridLayout.value.rows}, minmax(0, 1fr))`,
  };
});

async function cleanup() {
  if (cleaned) return;
  cleaned = true;
  stopDurationTimer();
  media.stopAndroidCallMode();
  await transport.stop();
  media.stopPreview();
}

// Any state other than idle/ringing means a call is in progress or being set
// up — ringing is excluded because it's the global incoming-call banner, not
// an active session tied to this page.
function isCallActive() {
  const s = call.state.value;
  return s !== "idle" && s !== "ringing";
}

// The whole call surface (top bar, tiles, controls) goes fullscreen, so
// mute / exit fullscreen / hang up stay reachable.
function toggleFullscreen() {
  if (document.fullscreenElement) {
    document.exitFullscreen().catch(() => {});
  } else {
    fullscreenTarget.value?.requestFullscreen?.().catch(() => {});
  }
}

function onFullscreenChange() {
  isFullscreen.value = !!document.fullscreenElement;
}

const peerVideoContainerRefs = new Map<string, (el: any) => void>();
const observedPeerContainers = new Map<string, HTMLElement>();
function registerPeerContainerRef(peerId: string) {
  let cached = peerVideoContainerRefs.get(peerId);
  if (!cached) {
    cached = (el: any) => {
      // Vue calls this with null when the tile unmounts (peer left) — stop
      // observing the old element so departed tiles don't pile up.
      const previous = observedPeerContainers.get(peerId);
      if (previous && previous !== el) {
        videoVisibilityObserver?.unobserve(previous);
        observedPeerContainers.delete(peerId);
      }
      if (el instanceof HTMLElement) {
        el.dataset.peerId = peerId;
        videoVisibilityObserver?.observe(el);
        observedPeerContainers.set(peerId, el);
      } else {
        peerVideoContainerRefs.delete(peerId);
      }
    };
    peerVideoContainerRefs.set(peerId, cached);
  }
  return cached;
}

let videoVisibilityObserver: IntersectionObserver | null = null;

const peerCanvasRefs = new Map<string, (el: any) => void>();
function registerPeerCanvasRef(peerId: string) {
  let cached = peerCanvasRefs.get(peerId);
  if (!cached) {
    cached = (el: any) => {
      const canvas = el instanceof HTMLCanvasElement ? el : null;
      transport.registerPeerCanvas(peerId, canvas);
      // Tile gone (peer left): drop the cached callback too.
      if (!canvas) peerCanvasRefs.delete(peerId);
    };
    peerCanvasRefs.set(peerId, cached);
  }
  return cached;
}

defineShortcuts({
  m: () => media.toggleAudio(),
  v: () => media.toggleVideo(),
  c: () => { if (!isLobby.value) chatOpen.value = !chatOpen.value; },
  f: () => { if (!isLobby.value) toggleFullscreen(); },
});

// Starts (or restarts) the receiving/sending pipeline for an active call.
// Called both on the lobby → connected transition and, defensively, on mount
// when the page is created with a call already connected (e.g. a stale
// remount) — the transition watcher below only fires on a change, so it
// never runs in that second case. Both can fire for the same connection
// (state flips to connected while onMounted awaits the preview), so the
// pipeline is single-flight: later callers share the first run.
let pipelinePromise: Promise<void> | null = null;
// Set once the pipeline has created the encoders; sending before that would
// only feed frames to a backend with no encoder.
let codecsReady = false;
function startConnectedPipeline() {
  if (!pipelinePromise) {
    pipelinePromise = runConnectedPipeline().catch((e) => {
      console.warn("[call] media pipeline failed to start:", e);
      // Let a later connected transition retry.
      pipelinePromise = null;
    });
  }
  return pipelinePromise;
}

async function runConnectedPipeline() {
  // Guards against starting after an unmount-triggered cleanup — starting
  // transport after cleanup would leak it with no owner to stop it.
  if (cleaned) return;

  stopDurationTimer();
  videoVisibilityObserver?.disconnect();

  videoVisibilityObserver = new IntersectionObserver((entries) => {
    const offscreen = new Set(offscreenPeers.value);
    for (const entry of entries) {
      const peerId = (entry.target as HTMLElement).dataset.peerId;
      if (!peerId) continue;
      if (entry.isIntersecting) offscreen.delete(peerId);
      else offscreen.add(peerId);
    }
    offscreenPeers.value = offscreen;
  }, { threshold: 0.1 });
  // Re-attach tiles that were observed by the previous observer instance.
  for (const el of observedPeerContainers.values()) videoVisibilityObserver.observe(el);

  // Receiving first: it picks up the current call-size profile, which the
  // encoder created by initCodecs must start with.
  // A receive failure (no playback worklet, bridge probe timeout) must not
  // also silence what we send.
  try {
    await transport.startReceiving(() => call.peers.value);
  } catch (e) {
    console.warn("[call] startReceiving failed:", e);
    toast.add({ title: "Can't play the other side's audio/video", description: String(e), color: "error" });
  }
  if (cleaned) return;
  // Every frame in and out rides the local media socket: if it never opens
  // (e.g. the OS blocks localhost cleartext), say so instead of a silent call.
  void waitForMediaWsOpen(MEDIA_WS_WARN_AFTER_MS).then((open) => {
    if (!open && !cleaned) {
      console.error("[call] media WebSocket did not open; no audio/video can flow");
      toast.add({
        title: "Audio/video channel unavailable",
        description: "The app couldn't open its local media connection. Copy the log from Settings and report it.",
        color: "error",
        duration: 0,
      });
    }
  });
  await transport.initCodecs(media.localStream.value);
  if (cleaned) return;
  codecsReady = true;

  if (media.localStream.value && call.peers.value.length > 0) {
    await transport.startSending(media.localStream.value);
  }

  callStartedAt = Date.now();
  startDurationTimer();
}

// ── Mount: redirect if no reason to be here, start camera preview ────
onMounted(async () => {
  if (call.state.value === "idle" || call.state.value === "ringing") {
    navigateTo("/");
    return;
  }

  requestWakeLock("screen").catch(() => {});

  if (route.query.audio === "1" || route.query.audio === "true") {
    media.setVideoMuted(true);
  }

  // Start camera preview for lobby (or active call)
  if (!media.localStream.value) await media.startPreview();
  if (cleaned || !isCallActive()) return;

  // Android: foreground service + communication audio mode, once
  // getUserMedia has the mic permission it needs.
  media.startAndroidCallMode(
    "Nafaq Call",
    directCallee.value
      ? (call.state.value === "connected" ? `In call with ${contactName(directCallee.value)}` : `Calling ${contactName(directCallee.value)}`)
      : "Call in progress",
    !media.videoMuted.value,
  );

  // Defense-in-depth: the transition watcher below never fires if we
  // mounted already-connected, so start the pipeline directly here.
  if (call.state.value === "connected") {
    await startConnectedPipeline();
  }
});

// The OS drops screen wake locks when the app is backgrounded: take it again
// on return while the call is still on.
function onVisibilityChange() {
  pageHidden.value = document.hidden;
  if (!document.hidden && !cleaned && isCallActive()) {
    requestWakeLock("screen").catch(() => {});
    media.refreshAndroidAudioState();
  }
}

// Removed automatically when the page unmounts.
useEventListener(document, "fullscreenchange", onFullscreenChange);
useEventListener(document, "visibilitychange", onVisibilityChange);

// ── Leaving /call always means leaving the call. The guard never prompts;
// only the desktop key rail asks "Leave the call?" first (AppRail). Torn down before navigation resolves so the
// backend session and call state are already reset by the time onUnmounted
// (or a fresh mount of /call) runs. endCall (not terminateCall) so leaving
// while still ringing the callee cancels the invite on their side too. ──
onBeforeRouteLeave(async () => {
  if (!isCallActive()) return;
  await cleanup();
  chat.clearMessages();
  await call.endCall({ navigate: false });
});

// ── Transition: lobby → active call when state becomes connected ─────
watch(() => call.state.value, async (newState, oldState) => {
  if (newState === "connected" && oldState !== "connected") {
    if (directCallee.value) {
      media.startAndroidCallMode(
        "Nafaq Call",
        `In call with ${contactName(directCallee.value)}`,
        !media.videoMuted.value,
      );
    }
    await startConnectedPipeline();
    return;
  }
  // Dropped back to idle without leaving the page ourselves (join failed,
  // invite declined or unanswered): don't strand the user in the lobby.
  // The toast outlives the navigation (UApp hosts it).
  if (newState === "idle" && !cleaned) {
    if (call.error.value) {
      toast.add({ title: "Call ended", description: call.error.value, color: "error" });
    }
    navigateTo("/");
  }
});

// ── Bind lobby video element ─────────────────────────────────────────
watch([() => media.localStream.value, lobbyVideoEl], ([stream, el]) => {
  if (el) el.srcObject = stream || null;
}, { immediate: true });

// ── Bind active-call video element ───────────────────────────────────
watch([() => media.localStream.value, localVideoEl], ([stream, el]) => {
  if (el) el.srcObject = stream || null;
}, { immediate: true });

// peers is mutated in place (push/splice), so a deep watch hands over the
// same array as old and new value — watch a copy to compare lengths.
watch(() => [...call.peers.value], async (peerIds, oldPeerIds) => {
  if (cleaned) return;
  // Notification sounds
  if (oldPeerIds && peerIds.length > oldPeerIds.length) playPeerConnected();
  if (oldPeerIds && peerIds.length < oldPeerIds.length) playPeerLeft();
  if (pinnedPeer.value && !peerIds.includes(pinnedPeer.value)) pinnedPeer.value = null;
  if ([...offscreenPeers.value].some(id => !peerIds.includes(id))) {
    offscreenPeers.value = new Set([...offscreenPeers.value].filter(id => peerIds.includes(id)));
  }
  if (codecsReady && media.localStream.value && peerIds.length > 0 && !transport.encoding.value) {
    await transport.startSending(media.localStream.value);
  }
});

// Local mute / camera-off / alone-in-call gate what capture sends.
watch(() => media.audioMuted.value, muted => transport.setAudioMuted(muted), { immediate: true });
watch(() => media.videoMuted.value, muted => transport.setVideoMuted(muted), { immediate: true });
watch(() => call.peers.value.length > 0, hasPeers => transport.setHasPeers(hasPeers), { immediate: true });

// The local stream changed. null → stream: the camera/mic came up after the
// call connected (slow permission prompt) — start sending now, or the call
// stays silent. stream → stream: a device switch mid-call; startPreview
// swaps synchronously, so compare the two directly and restart.
watch(() => media.localStream.value, async (newStream, oldStream) => {
  if (cleaned || !newStream || newStream === oldStream) return;
  if (!oldStream) {
    if (call.state.value === "connected" && codecsReady && !transport.encoding.value && call.peers.value.length > 0) {
      try {
        await transport.startSending(newStream);
      } catch (e) {
        console.warn("[call] startSending after late stream failed:", e);
      }
    }
    return;
  }
  if (!transport.encoding.value || call.peers.value.length === 0) return;
  try {
    // Read the stream again after the restart's awaits: a second switch in
    // between already replaced (and stopped) newStream.
    await transport.restartSending(() => media.localStream.value ?? newStream);
  } catch (e) {
    console.warn("[call] restartSending failed:", e);
  }
});

// Unread message tracking + notification sound
watch(() => chat.messages.value.length, (newLen, oldLen) => {
  if (newLen > (oldLen ?? 0)) {
    const latest = chat.messages.value[newLen - 1];
    if (latest?.sender === "peer") {
      if (!chatOpen.value) {
        unreadCount.value++;
        playMessageReceived();
      }
    }
  }
});

watch(chatOpen, (open) => {
  if (open) unreadCount.value = 0;
});

onUnmounted(async () => {
  releaseWakeLock();
  videoVisibilityObserver?.disconnect();
  videoVisibilityObserver = null;
  if (document.fullscreenElement) document.exitFullscreen().catch(() => {});

  await cleanup();

  // Fallback teardown: guarantees the Rust-side session and call state don't
  // outlive this page even if a leave path bypassed the route guard above.
  // No-op when handleEndCall or the route guard already tore down the call,
  // since endCall() always leaves state at "idle".
  if (isCallActive()) {
    chat.clearMessages();
    await call.endCall({ navigate: false });
  }
});

async function handleEndCall() {
  // Finish transport/media teardown before endCall navigates away, so DOM
  // cleanup (canvas dereg, capture element removal) isn't racing navigation.
  await cleanup();
  chat.clearMessages();
  await call.endCall();
}

function handleSendChat(text: string) {
  if (call.peers.value.length > 0) {
    chat.sendMessageToAll(text);
  }
}

function setAudioRoute(route: string) {
  if (!media.setAndroidAudioRoute(route as AndroidAudioRoute)) {
    toast.add({ title: "Couldn't switch audio output", color: "warning" });
  }
}

async function flipCamera() {
  try {
    await media.flipCamera();
  } catch (e) {
    toast.add({ title: "Couldn't flip the camera", description: String(e), color: "error" });
  }
}
</script>

<template>
  <div class="dark h-full flex relative bg-black safe-area-top safe-area-bottom safe-area-x overflow-hidden">

    <!-- ═══════════════════════ LOBBY VIEW ═══════════════════════ -->
    <template v-if="isLobby">
      <div class="flex min-h-0 flex-1 flex-col">
        <div class="min-h-0 flex-1 overflow-y-auto">
          <!-- Phones and md: one centred column. lg: the preview on the left,
               status / callee / mic (and the ticket) in a 360px column on the
               right; the `contents` wrappers only group them from lg. -->
          <div
            class="mx-auto flex min-h-full w-full max-w-md flex-col justify-center gap-4 px-[18px] pt-3 pb-4 md:max-w-[480px] lg:grid lg:max-w-[1080px] lg:grid-cols-[minmax(0,1fr)_360px] lg:content-center lg:gap-x-7 lg:gap-y-6 lg:px-7"
          >

            <!-- Kind + encryption -->
            <div class="flex items-center justify-between lg:col-span-2">
              <span class="label flex items-center gap-2">
                <StatusLed color="primary" blink />
                {{ directCallee ? "Outgoing · 1:1" : "Group call" }}
              </span>
              <span class="label flex items-center gap-1.5">
                <UIcon name="i-lucide-lock" class="size-[13px]" />
                E2E
              </span>
            </div>

            <div class="contents lg:col-start-2 lg:row-start-2 lg:flex lg:flex-col lg:gap-6 lg:self-end">
              <!-- Status + ring timer -->
              <LcdReadout class="mx-1 flex items-center justify-between gap-3 px-3 py-2.5">
                <span class="flex items-center gap-2.5">
                  <NafaqMark v-if="!directCallee" :state="lobbyMark" :size="20" decorative />
                  <span class="text-[11px] leading-none font-bold tracking-[0.24em]" role="status">
                    {{ lobbyStatus }}<span class="nf-blink" aria-hidden="true">…</span>
                  </span>
                </span>
                <SegmentDigits :value="lobbyElapsed" :label="`Waiting ${lobbyElapsed}`" :height="20" />
              </LcdReadout>

              <!-- 1:1 ringing: who we're calling -->
              <div v-if="directCallee" class="flex items-center gap-4 px-0.5 py-1.5">
                <!-- The mark takes the place of the avatar's ring pulse. -->
                <div class="flex size-[96px] shrink-0 items-center justify-center rounded-[6px] bg-lcd shadow-[inset_0_0_0_1px_#262626]">
                  <NafaqMark :state="lobbyMark" :size="76" decorative />
                </div>
                <div class="min-w-0">
                  <p class="overflow-hidden whitespace-nowrap">
                    <span class="nf-dm text-[clamp(28px,11vw,44px)] [--nf-dm-pitch:3.4px] [--nf-dm-stroke:1.4px]">
                      {{ contactName(directCallee).toUpperCase() }}
                    </span>
                  </p>
                  <p class="mt-2 truncate font-mono text-[10.5px] tracking-[0.14em] text-muted">
                    {{ shortId(directCallee) }}<template v-if="calleeIsContact"> · CONTACT</template>
                  </p>
                </div>
              </div>
            </div>

            <!-- Camera preview with registration ticks -->
            <div class="nf-ticks relative aspect-video w-full overflow-hidden rounded-[5px] bg-neutral-950 ring-1 ring-[#2e2e2e] lg:col-start-1 lg:row-span-2 lg:row-start-2 lg:self-center">
              <video
                ref="lobby-video"
                autoplay
                muted
                playsinline
                class="h-full w-full bg-neutral-950 object-contain"
                :class="{ '-scale-x-100': media.facingMode.value !== 'environment' }"
              />
              <div v-if="!media.localStream.value" class="absolute inset-0 flex flex-col items-center justify-center gap-[10px] bg-neutral-950">
                <UIcon name="i-lucide-video" class="size-[20px] text-dimmed" />
                <p class="text-xs text-muted">
                  {{ media.error.value || "Starting camera..." }}
                </p>
              </div>
              <CallSelfVideoOverlay :audio-muted="media.audioMuted.value" :video-muted="media.videoMuted.value" />
              <span class="nf-tag top-3 left-4 text-muted">Preview</span>
              <span class="nf-tag bottom-2 left-2">
                <StatusLed :color="media.videoMuted.value ? 'off' : 'error'" />
                {{ media.videoMuted.value ? "Cam off" : "Cam on" }}
              </span>
            </div>

            <div class="contents lg:col-start-2 lg:row-start-3 lg:flex lg:flex-col lg:gap-6 lg:self-start">
              <!-- Mic meter -->
              <div>
                <div class="mb-[7px] flex justify-between">
                  <span class="label text-[9px]">Mic in</span>
                  <span
                    class="font-mono text-[9px] font-bold tracking-[0.12em]"
                    :class="media.audioMuted.value ? 'text-error' : 'text-primary'"
                  >{{ media.audioMuted.value ? "MUTED" : "LIVE" }}</span>
                </div>
                <SegmentMeter
                  :value="media.audioMuted.value ? 0 : media.micLevel.value"
                  :segments="20"
                  peak
                  :height="12"
                />
              </div>

              <!-- Group call: share the ticket, or invite contacts -->
              <template v-if="!directCallee">
                <div v-if="call.state.value !== 'joining'" class="space-y-3">
                  <TicketCreate :ticket="callTicket" :state="call.state.value" />
                  <UButton
                    block
                    color="neutral"
                    icon="i-lucide-user-plus"
                    label="Invite a contact"
                    :disabled="call.state.value !== 'waiting'"
                    @click="inviteModalOpen = true"
                  />
                </div>
              </template>
            </div>
          </div>
        </div>

        <!-- Pre-call dock: mirrors the in-call CallControls dock. -->
        <div class="flex shrink-0 justify-center px-2 pt-2.5 pb-2">
          <div
            class="flex max-w-full flex-nowrap items-start gap-[3px] rounded-[12px] border border-seam bg-panel p-[6px] pb-[5px] shadow-[0_0_0_1px_#262626,0_18px_40px_-16px_rgba(0,0,0,0.9)] sm:gap-[7px] sm:p-[9px] sm:pb-[7px]"
            role="toolbar"
            aria-label="Call controls"
          >
            <!-- Mic + live level strip -->
            <div class="flex shrink-0 flex-col items-center gap-[5px]">
              <KeyWell role="group" aria-label="Microphone">
                <UToggle
                  :model-value="media.audioMuted.value"
                  :icon="media.audioMuted.value ? 'i-lucide-mic-off' : 'i-lucide-mic'"
                  color="neutral"
                  variant="subtle"
                  active-color="error"
                  active-variant="solid"
                  class="relative size-[42px] justify-center rounded-[6px] p-0 aria-pressed:translate-y-0 aria-pressed:shadow-(--nf-key-danger) sm:size-[48px]"
                  :ui="{ leadingIcon: 'size-[20px]' }"
                  aria-label="Mute microphone"
                  @update:model-value="media.toggleAudio()"
                >
                  <template #trailing>
                    <template v-if="!media.audioMuted.value">
                      <StatusLed color="primary" size="sm" class="absolute top-[5px] left-[5px]" />
                      <span class="absolute bottom-[5px] left-1/2 flex -translate-x-1/2 gap-[1.5px]" aria-hidden="true">
                        <i
                          v-for="i in 5"
                          :key="i"
                          class="h-[2px] w-[3px]"
                          :class="media.micLevel.value * 5 >= i - 0.5 ? 'bg-(--ui-color-primary-400)' : 'bg-white/15'"
                        />
                      </span>
                    </template>
                  </template>
                </UToggle>
                <CallDeviceDropdown
                  v-if="!isMobile && media.microphones.value.length > 0"
                  label="MICROPHONE"
                  :devices="media.microphones.value"
                  :selected-id="media.selectedMic.value"
                  @select="media.switchMic($event)"
                />
              </KeyWell>
              <span class="legend" :class="{ 'text-error': media.audioMuted.value }">{{ media.audioMuted.value ? "Muted" : "Mic" }}</span>
            </div>

            <!-- Camera (+ flip, attached, when there's more than one camera) -->
            <div class="flex shrink-0 flex-col items-center gap-[5px]">
              <KeyWell role="group" aria-label="Camera">
                <UToggle
                  :model-value="media.videoMuted.value"
                  :icon="media.videoMuted.value ? 'i-lucide-video-off' : 'i-lucide-video'"
                  color="neutral"
                  variant="subtle"
                  active-color="error"
                  active-variant="solid"
                  class="relative size-[42px] justify-center rounded-[6px] p-0 aria-pressed:translate-y-0 aria-pressed:shadow-(--nf-key-danger) sm:size-[48px]"
                  :ui="{ leadingIcon: 'size-[20px]' }"
                  aria-label="Turn camera off"
                  @update:model-value="media.toggleVideo()"
                >
                  <template #trailing>
                    <StatusLed v-if="!media.videoMuted.value" color="primary" size="sm" class="absolute top-[5px] left-[5px]" />
                  </template>
                </UToggle>
                <CallDeviceDropdown
                  v-if="!isMobile && media.cameras.value.length > 0"
                  label="CAMERA"
                  :devices="media.cameras.value"
                  :selected-id="media.selectedCamera.value"
                  @select="media.switchCamera($event)"
                />
                <UButton
                  v-if="isMobile || media.cameras.value.length >= 2"
                  icon="i-lucide-switch-camera"
                  color="neutral"
                  class="relative size-[42px] justify-center rounded-[6px] p-0 sm:size-[48px]"
                  :ui="{ leadingIcon: 'size-[20px]' }"
                  aria-label="Flip camera"
                  @click="flipCamera"
                />
              </KeyWell>
              <span class="legend" :class="{ 'text-error': media.videoMuted.value }">
                {{ media.videoMuted.value ? "Cam off" : (isMobile || media.cameras.value.length >= 2 ? "Cam · Flip" : "Cam") }}
              </span>
            </div>

            <div class="mx-[2px] mt-[4px] mb-[15px] w-px shrink-0 self-stretch bg-seam" aria-hidden="true" />

            <!-- Cancel: the same red key as the in-call hang-up. -->
            <div class="flex shrink-0 flex-col items-center gap-[5px]">
              <UButton
                :label="directCallee ? 'Cancel call' : 'Cancel'"
                icon="i-lucide-phone-off"
                color="error"
                variant="solid"
                class="h-[42px] gap-2 rounded-[6px] px-4 sm:h-[48px]"
                :ui="{ leadingIcon: 'size-[18px]' }"
                @click="handleEndCall"
              />
              <span class="legend">End</span>
            </div>
          </div>
        </div>
      </div>
    </template>

    <!-- ═══════════════════ ACTIVE CALL VIEW ═══════════════════ -->
    <template v-else>
      <!-- Fullscreen target: stage column and in-call chat together. -->
      <div ref="fullscreen-target" class="dark relative flex min-h-0 min-w-0 flex-1 bg-black">
        <div class="relative flex min-w-0 flex-1 flex-col bg-black">
        <!-- Last peer left prompt -->
        <div
          v-if="call.allPeersLeft.value"
          class="absolute inset-0 z-30 flex items-center justify-center bg-black/85 p-6"
        >
          <div class="space-y-5 text-center">
            <NafaqMark state="call-ended" :size="48" decorative class="mx-auto" />
            <p class="font-mono text-[11px] font-bold uppercase tracking-[0.18em] text-muted">
              Everyone has left
            </p>
            <div class="flex flex-wrap justify-center gap-3">
              <UButton label="Invite someone" color="neutral" icon="i-lucide-user-plus" @click="inviteModalOpen = true" />
              <UButton label="Leave call" color="error" variant="solid" icon="i-lucide-phone-off" @click="handleEndCall" />
            </div>
          </div>
        </div>

        <!-- Autoplay policy kept remote audio paused (no gesture since the
             call started, e.g. joined without a mic): ask for one tap. -->
        <UButton
          v-if="transport.playbackNeedsGesture.value && !call.allPeersLeft.value"
          variant="solid"
          icon="i-lucide-volume-2"
          label="Tap to enable sound"
          class="absolute top-[74px] left-1/2 z-30 -translate-x-1/2"
          @click="transport.unlockPlayback()"
        />

        <!-- Media warning/error during active call (e.g. camera unavailable) -->
        <div
          v-if="media.error.value && !call.allPeersLeft.value"
          role="status"
          class="absolute top-[74px] left-1/2 z-20 flex max-w-[90%] -translate-x-1/2 items-center gap-2 rounded-[4px] border border-warning/60 bg-black/90 px-3 py-1.5 font-mono text-[10px] font-bold tracking-[0.1em] text-warning"
        >
          <UIcon name="i-lucide-triangle-alert" class="size-3.5 shrink-0" />
          <span class="truncate">{{ media.error.value }}</span>
        </div>

        <!-- Top bar: segment timer, who, quality -->
        <div class="absolute top-0 right-0 left-0 z-20 flex items-start justify-between gap-2 bg-gradient-to-b from-black/80 to-transparent px-3 pt-2.5 pb-7 sm:px-4 sm:pt-3.5">
          <LcdReadout :bezel="false" class="flex min-w-0 items-center gap-2.5 bg-[#0a0a0a]/90 py-[7px] ps-[9px] pe-2.5">
            <NafaqMark
              :state="selfMark"
              :value="selfMark === 'call-speaking' ? media.micLevel.value : 0"
              :size="20"
              :label="media.audioMuted.value ? 'Microphone muted' : 'Microphone live'"
            />
            <SegmentDigits :value="callDuration" :label="`Call time ${callDuration}`" :height="22" />
            <span class="min-w-0 text-[9.5px] leading-tight font-bold tracking-[0.14em] text-toned">
              <span class="block truncate uppercase">
                <template v-if="call.peers.value.length === 1">{{ peerLabel(call.peers.value[0]!) }}</template>
                <template v-else>{{ call.peers.value.length }} peer{{ call.peers.value.length !== 1 ? "s" : "" }}</template>
              </span>
              <span class="block text-[8.5px] tracking-[0.12em] text-dimmed">
                {{ call.peers.value.length > 1 ? "GROUP · E2E" : "E2E · P2P" }}
              </span>
            </span>
          </LcdReadout>
          <div class="flex shrink-0 items-center gap-1.5">
            <ConnectionPathBadge
              v-if="primaryCallPath"
              :transport="primaryCallPath.transport"
              :rtt-ms="primaryCallPath.rttMs"
              variant="pill"
            />
            <CallConnectionQuality :quality="transport.connectionQuality.value" />
            <UButton
              :icon="isFullscreen ? 'i-lucide-minimize' : 'i-lucide-maximize'"
              color="neutral"
              size="sm"
              :aria-label="isFullscreen ? 'Exit fullscreen' : 'Enter fullscreen'"
              @click="toggleFullscreen"
            />
          </div>
        </div>

        <!-- Video area -->
        <div class="relative min-h-0 flex-1 px-2 pt-[66px] pb-2 sm:px-3 sm:pt-[74px] sm:pb-3">
          <!-- Per-peer video grid -->
          <div class="grid h-full w-full gap-1.5 sm:gap-2" :style="gridStyle">
            <div
              v-for="peer in call.peers.value"
              :key="peer"
              :ref="registerPeerContainerRef(peer)"
              :data-peer-id="peer"
              :role="isGroupCall ? 'button' : undefined"
              :tabindex="isGroupCall ? 0 : undefined"
              :aria-pressed="isGroupCall ? pinnedPeer === peer : undefined"
              class="relative flex min-h-0 items-center justify-center overflow-hidden rounded-[4px] bg-black ring-1 focus-visible:outline-2 focus-visible:outline-primary"
              :class="[
                isPeerTroubled(peer) ? 'ring-warning' : (pinnedPeer === peer && isGroupCall ? 'ring-[#4a4a4a]' : 'ring-[#2a2a2a]'),
                { 'nf-speaking': transport.peerSpeakingMap.value[peer] && !isPeerTroubled(peer), 'cursor-pointer': isGroupCall },
              ]"
              :style="tileStyle(peer)"
              :title="isGroupCall ? (pinnedPeer === peer ? 'Unpin' : 'Pin') : undefined"
              @click="onTileClick(peer, $event)"
              @keydown.enter.prevent="onTileKeydown(peer, $event)"
              @keydown.space.prevent="onTileKeydown(peer, $event)"
            >
              <canvas
                :ref="registerPeerCanvasRef(peer)"
                class="block h-auto max-h-full w-auto max-w-full bg-black"
                @dblclick="toggleFullscreen"
              />
              <!-- Camera off: a dot-matrix monogram instead of a black tile -->
              <div
                v-if="call.peerVideoOff.value[peer]"
                class="nf-dotgrid pointer-events-none absolute inset-0 flex items-center justify-center bg-[#0b0b0b]"
              >
                <span class="nf-dm text-[clamp(56px,18vmin,96px)] [--nf-dm-pitch:4px] [--nf-dm-stroke:3px]" aria-hidden="true">
                  {{ avatarLetter(peerLabel(peer)) }}
                </span>
              </div>
              <span class="nf-tag bottom-1.5 left-1.5 max-w-[70%]" :class="isPeerSuspect(peer) ? 'text-warning' : ''">
                <StatusLed
                  :color="isPeerSuspect(peer) ? 'warning' : (transport.peerSpeakingMap.value[peer] ? 'success' : 'off')"
                  :blink="isPeerSuspect(peer)"
                />
                <span class="truncate">{{ peerLabel(peer) }}</span>
                <ConnectionPathBadge
                  v-if="isGroupCall && callPeerPaths[peer]"
                  :transport="callPeerPaths[peer]!.transport"
                  :rtt-ms="callPeerPaths[peer]!.rttMs"
                  variant="inline"
                />
              </span>
              <!-- Remote mute / camera-off state (from the peer's control messages) -->
              <div
                v-if="call.peerMuted.value[peer] || call.peerVideoOff.value[peer]"
                class="absolute top-1.5 left-1.5 flex items-center gap-1"
              >
                <span
                  v-if="call.peerMuted.value[peer]"
                  class="flex size-[22px] items-center justify-center rounded-[3px] bg-(--ui-color-error-500)"
                  title="Muted"
                  aria-label="Muted"
                >
                  <UIcon name="i-lucide-mic-off" class="size-3 text-white" />
                </span>
                <span
                  v-if="call.peerVideoOff.value[peer]"
                  class="flex size-[22px] items-center justify-center rounded-[2px] bg-black/85 shadow-[inset_0_0_0_1px_rgba(255,255,255,0.07)]"
                  title="Camera off"
                  aria-label="Camera off"
                >
                  <UIcon name="i-lucide-video-off" class="size-3 text-muted" />
                </span>
              </div>
              <div class="absolute top-1.5 right-1.5 flex items-center gap-1.5">
                <span v-if="pinnedPeer === peer && isGroupCall" class="nf-tag static text-toned">Pin</span>
                <span v-if="transport.activeSpeaker.value === peer" class="nf-tag static text-primary shadow-[inset_0_0_0_1px_color-mix(in_oklab,var(--ui-primary)_55%,transparent)]">Speaker</span>
                <button
                  class="flex size-[28px] items-center justify-center rounded-[2px] bg-black/80 shadow-[inset_0_0_0_1px_rgba(255,255,255,0.07)] transition-colors focus-visible:outline-2 focus-visible:outline-primary disabled:cursor-default"
                  :class="isPeerStarred(peer) ? 'text-yellow-400' : 'text-dimmed hover:text-yellow-400'"
                  :disabled="isPeerStarred(peer)"
                  :title="isPeerStarred(peer) ? 'Saved as contact' : 'Save as contact'"
                  :aria-label="isPeerStarred(peer) ? 'Saved as contact' : 'Save as contact'"
                  @click.stop="handleStar(peer)"
                >
                  <UIcon name="i-lucide-star" class="size-4" :class="isPeerStarred(peer) ? '[&>path]:fill-current fill-current' : ''" />
                </button>
              </div>
              <CallPeerReconnectingOverlay
                :status="peerConnectionStatuses[peer]"
                :can-retry="!!call.joinedTicket.value"
                @retry="retryPeer"
                @hang-up="handleEndCall"
              />
            </div>
          </div>

          <!-- Fallback when no peers -->
          <div v-if="call.peers.value.length === 0" class="absolute inset-0 flex items-center justify-center">
            <span class="flex items-center gap-2 font-mono text-[10px] font-bold uppercase tracking-[0.16em] text-dimmed">
              <StatusLed color="primary" blink />
              Waiting for peers…
            </span>
          </div>

          <!-- Self view: compact on phones, collapsible to a pill so it never
               hides the remote video. -->
          <button
            v-if="selfViewCollapsed"
            class="absolute right-4 bottom-4 z-10 flex h-[28px] items-center gap-1.5 rounded-[3px] bg-black/90 px-[9px] font-mono text-[9.5px] font-bold tracking-[0.14em] text-primary shadow-[inset_0_0_0_1px_#3a3a3a] focus-visible:outline-2 focus-visible:outline-primary sm:right-5 sm:bottom-5"
            aria-label="Show self view"
            @click="selfViewCollapsed = false"
          >
            <UIcon :name="media.audioMuted.value ? 'i-lucide-mic-off' : 'i-lucide-video'" class="size-[13px]" :class="media.audioMuted.value ? 'text-error' : ''" />
            YOU
            <UIcon name="i-lucide-chevron-up" class="size-[13px]" />
          </button>
          <div
            v-show="!selfViewCollapsed"
            class="absolute right-4 bottom-4 z-10 aspect-[3/4] w-[96px] overflow-hidden rounded-[4px] bg-black shadow-[0_0_0_1px_#3a3a3a,0_10px_24px_-8px_#000] sm:right-5 sm:bottom-5 sm:aspect-video sm:w-[220px]"
          >
            <div v-if="!media.localStream.value" class="absolute inset-0 flex items-center justify-center bg-black">
              <UIcon name="i-lucide-video" class="size-5 text-dimmed" />
            </div>
            <video
              ref="local-video"
              autoplay
              muted
              playsinline
              class="h-full w-full bg-black object-cover sm:object-contain"
              :class="{ '-scale-x-100': media.facingMode.value !== 'environment' }"
            />
            <CallSelfVideoOverlay :audio-muted="media.audioMuted.value" :video-muted="media.videoMuted.value" />
            <span class="nf-tag bottom-1 left-1 px-[5px] py-[3px] text-[8.5px] text-primary">You</span>
            <button
              class="absolute top-1 left-1 z-30 flex size-[24px] items-center justify-center rounded-[2px] bg-black/80 text-muted hover:text-highlighted focus-visible:outline-2 focus-visible:outline-primary"
              aria-label="Hide self view"
              @click="selfViewCollapsed = true"
            >
              <UIcon name="i-lucide-chevron-down" class="size-[14px]" />
            </button>
          </div>
        </div>

        <!-- Controls: the dock strip. -->
        <div ref="dock-row" class="relative z-20 flex shrink-0 justify-center px-[6px] pt-[2px] pb-[10px] sm:px-5 sm:pt-1 sm:pb-[18px]">
          <CallControls
            :audio-muted="media.audioMuted.value"
            :mic-level="media.micLevel.value"
            :video-muted="media.videoMuted.value"
            :chat-open="chatOpen"
            :can-share-connection="!!callTicket"
            :microphones="media.microphones.value"
            :cameras="media.cameras.value"
            :speakers="media.speakers.value"
            :selected-mic="media.selectedMic.value"
            :selected-camera="media.selectedCamera.value"
            :selected-speaker="media.selectedSpeaker.value"
            :can-pick-speaker="media.canPickSpeaker"
            :unread-count="unreadCount"
            :is-mobile="isMobile"
            :is-android="media.isAndroidPlatform.value"
            :audio-route="media.androidAudioRoute.value"
            :has-bluetooth="media.hasBluetoothAudio.value"
            can-invite
            @toggle-audio="media.toggleAudio()"
            @toggle-video="media.toggleVideo()"
            @toggle-chat="chatOpen = !chatOpen"
            @show-connection="shareModalOpen = true"
            @invite="inviteModalOpen = true"
            @end-call="handleEndCall"
            @switch-mic="media.switchMic($event)"
            @switch-camera="media.switchCamera($event)"
            @switch-speaker="media.switchSpeaker($event)"
            @flip-camera="flipCamera"
            @set-audio-route="setAudioRoute"
          />
        </div>
      </div>

      <!-- Chat: overlay on phones, over the stage at md, a column from lg -->
      <ChatSidebar
        v-if="chatOpen"
        :dock-inset="dockRowHeight"
        :messages="chat.messages.value"
        :display-name="call.displayName.value"
        :peer-names="call.peerNames.value"
        @send="handleSendChat"
        @close="chatOpen = false"
      />
      </div>

      <ConnectionShareModal
        v-model:open="shareModalOpen"
        :ticket="callTicket"
        title="Share call ticket"
        description="Anyone with this ticket can join the call: scan the QR code or paste the ticket in Join Call."
      />
    </template>

    <InviteContactModal v-model:open="inviteModalOpen" />
  </div>
</template>

<style scoped>
/* Name / status tags laid over video. */
.nf-tag {
  position: absolute;
  z-index: 2;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 7px;
  border-radius: 2px;
  background: rgb(10 10 10 / 0.85);
  box-shadow: inset 0 0 0 1px rgb(255 255 255 / 0.07);
  font: 700 9.5px/1 var(--font-mono);
  letter-spacing: 0.14em;
  text-transform: uppercase;
  color: var(--ui-text);
}
.nf-tag.static {
  position: static;
}

/* Corner registration ticks on the preview. */
.nf-ticks::before,
.nf-ticks::after {
  content: "";
  position: absolute;
  z-index: 2;
  width: 10px;
  height: 10px;
  border-color: rgb(255 255 255 / 0.5);
  border-style: solid;
  pointer-events: none;
}
.nf-ticks::before {
  top: 8px;
  left: 8px;
  border-width: 1px 0 0 1px;
}
.nf-ticks::after {
  right: 8px;
  bottom: 8px;
  border-width: 0 1px 1px 0;
}
</style>
