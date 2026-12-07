<script setup lang="ts">
import { useEventListener, useIntervalFn, useMediaQuery, useWakeLock } from "@vueuse/core";
import { platform } from "@tauri-apps/plugin-os";
import { useNodeRuntime } from "~/composables/useNodeRuntime";
import type { AndroidAudioRoute } from "~/composables/useMedia";
import { avatarLetter } from "~/utils/format";
import { waitForMediaWsOpen } from "~/composables/media/mediaWs";

const MEDIA_WS_WARN_AFTER_MS = 8000;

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
  if (left) toast.add({ title: `${left.name} left the call`, icon: "i-heroicons-arrow-right-start-on-rectangle", duration: 3000 });
});

// What a peer said their name is, else our contact name, else a short id.
function peerLabel(peerId: string): string {
  return call.peerNames.value[peerId] || contactName(peerId);
}

const starredPeers = ref<Set<string>>(new Set());

async function handleStar(peerId: string) {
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

// 1:1 ring (we invited one contact over DM) vs. an open group call whose
// ticket is shared by hand.
const directCallee = computed(() => call.invitedPeerId.value);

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

// Portrait phones stack two tiles instead of squeezing them side by side.
const isWide = useMediaQuery("(min-width: 640px)");
const gridLayout = computed(() => {
  const count = call.peers.value.length;
  if (count <= 1) return { cols: 1, rows: 1 };
  if (count === 2) return isWide.value ? { cols: 2, rows: 1 } : { cols: 1, rows: 2 };
  if (count <= 4) return { cols: 2, rows: 2 };
  const cols = isWide.value ? 3 : 2;
  return { cols, rows: Math.ceil(count / cols) };
});
const gridStyle = computed(() => ({
  gridTemplateColumns: `repeat(${gridLayout.value.cols}, minmax(0, 1fr))`,
  gridTemplateRows: `repeat(${gridLayout.value.rows}, minmax(0, 1fr))`,
}));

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
  c: () => { chatOpen.value = !chatOpen.value; },
  f: () => toggleFullscreen(),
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
    for (const entry of entries) {
      const peerId = (entry.target as HTMLElement).dataset.peerId;
      if (peerId) {
        transport.setPeerVideoPaused(peerId, !entry.isIntersecting);
      }
    }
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

  // Start camera preview for lobby (or active call)
  if (!media.localStream.value) await media.startPreview();
  if (cleaned || !isCallActive()) return;

  // Android: foreground service + communication audio mode, once
  // getUserMedia has the mic permission it needs.
  media.startAndroidCallMode(
    "Nafaq Call",
    directCallee.value ? `Calling ${contactName(directCallee.value)}` : "Call in progress",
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
  if (!document.hidden && !cleaned && isCallActive()) {
    requestWakeLock("screen").catch(() => {});
    media.refreshAndroidAudioState();
  }
}

// Removed automatically when the page unmounts.
useEventListener(document, "fullscreenchange", onFullscreenChange);
useEventListener(document, "visibilitychange", onVisibilityChange);

// ── Leaving /call always means leaving the call — no confirmation prompt,
// the decision is unambiguous. Torn down before navigation resolves so the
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
      <div class="flex-1 min-h-0 overflow-y-auto">
        <div class="min-h-full flex flex-col items-center justify-center p-6 sm:p-8 gap-6 sm:gap-8">

          <!-- 1:1 ringing: who we're calling -->
          <div v-if="directCallee" class="flex flex-col items-center gap-3 text-center">
            <div class="ring-pulse">
              <UAvatar :text="avatarLetter(contactName(directCallee))" size="3xl" color="primary" />
            </div>
            <p class="text-sm font-black tracking-widest text-highlighted">{{ contactName(directCallee) }}</p>
            <p class="text-xs text-muted tracking-widest uppercase">
              {{ call.state.value === 'joining' ? 'Connecting…' : 'Calling…' }}
            </p>
          </div>

          <!-- Camera preview -->
          <div class="relative w-full max-w-md aspect-video overflow-hidden rounded-[20px] bg-neutral-950 ring-1 ring-white/10 shadow-[0_24px_60px_-20px_rgba(0,0,0,0.9)]">
            <video ref="lobby-video" autoplay muted playsinline class="w-full h-full object-contain bg-neutral-950" />
            <div v-if="!media.localStream.value" class="absolute inset-0 flex flex-col items-center justify-center gap-[10px] bg-neutral-950">
              <span class="flex size-[44px] items-center justify-center rounded-full bg-white/5">
                <UIcon name="i-lucide-video" class="size-[20px] text-dimmed" />
              </span>
              <p class="text-muted text-xs">
                {{ media.error.value || "Starting camera..." }}
              </p>
            </div>
            <CallSelfVideoOverlay :audio-muted="media.audioMuted.value" :video-muted="media.videoMuted.value" />
          </div>

          <!-- Pre-call dock: mirrors the in-call CallControls dock. All buttons
               are variant="ghost" so the global hard shadow / hover translate
               doesn't apply; the classes own colour + shape. -->
          <div
            class="flex max-w-full flex-nowrap items-center gap-[4px] rounded-full border border-white/10 bg-neutral-900/70 p-[5px] shadow-[0_12px_40px_-12px_rgba(0,0,0,0.9)] backdrop-blur-xl backdrop-saturate-150 sm:gap-[8px] sm:p-[8px]"
            role="toolbar"
            aria-label="Call controls"
          >
            <!-- Mic + live input level (halo on the button, bars in the pill) -->
            <div class="flex shrink-0 items-center rounded-full bg-white/10" role="group" aria-label="Microphone">
              <UToggle
                :model-value="media.audioMuted.value"
                :icon="media.audioMuted.value ? 'i-lucide-mic-off' : 'i-lucide-mic'"
                color="neutral"
                variant="ghost"
                active-color="neutral"
                active-variant="ghost"
                size="xl"
                class="relative shrink-0 justify-center rounded-full p-0 size-[44px] sm:size-[48px] active:scale-95 transition-[background-color,color,scale,box-shadow] duration-150 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
                :class="media.audioMuted.value ? 'bg-red-500 text-white hover:bg-red-400 active:bg-red-400' : 'bg-transparent text-highlighted hover:bg-white/10 active:bg-white/15'"
                :style="!media.audioMuted.value && media.micLevel.value > 0.02
                  ? { boxShadow: `0 0 0 ${(Math.min(1, media.micLevel.value) * 5).toFixed(1)}px color-mix(in oklab, var(--ui-primary) 55%, transparent)` }
                  : undefined"
                :ui="{ leadingIcon: 'size-[20px]' }"
                aria-label="Mute microphone"
                @update:model-value="media.toggleAudio()"
              />
              <div class="flex h-[18px] items-end gap-[3px] ps-[6px] pe-[14px]" aria-hidden="true">
                <span
                  v-for="i in 5"
                  :key="i"
                  class="w-[3px] rounded-full transition-colors duration-75"
                  :class="!media.audioMuted.value && media.micLevel.value * 5 >= i - 0.5 ? 'bg-primary' : 'bg-white/20'"
                  :style="{ height: `${4 + i * 2.8}px` }"
                />
              </div>
            </div>

            <!-- Camera (+ flip, attached, when there's more than one camera) -->
            <div class="flex shrink-0 items-center rounded-full bg-white/10" role="group" aria-label="Camera">
              <UToggle
                :model-value="media.videoMuted.value"
                :icon="media.videoMuted.value ? 'i-lucide-video-off' : 'i-lucide-video'"
                color="neutral"
                variant="ghost"
                active-color="neutral"
                active-variant="ghost"
                size="xl"
                class="relative shrink-0 justify-center rounded-full p-0 size-[44px] sm:size-[48px] active:scale-95 transition-[background-color,color,scale] duration-150 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
                :class="media.videoMuted.value ? 'bg-red-500 text-white hover:bg-red-400 active:bg-red-400' : 'bg-transparent text-highlighted hover:bg-white/10 active:bg-white/15'"
                :ui="{ leadingIcon: 'size-[20px]' }"
                aria-label="Turn camera off"
                @update:model-value="media.toggleVideo()"
              />
              <UButton
                v-if="isMobile || media.cameras.value.length >= 2"
                icon="i-lucide-switch-camera"
                color="neutral"
                variant="ghost"
                size="xl"
                class="relative shrink-0 justify-center rounded-full p-0 size-[44px] sm:size-[48px] bg-transparent text-highlighted hover:bg-white/10 active:bg-white/15 active:scale-95 transition-[background-color,color,scale] duration-150 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
                :ui="{ leadingIcon: 'size-[20px]' }"
                aria-label="Flip camera"
                @click="flipCamera"
              />
            </div>

            <div class="mx-[2px] h-[24px] w-px shrink-0 bg-white/15" aria-hidden="true" />

            <!-- Cancel: same red pill as the in-call hang-up (icon-only on
                 phones so the dock never wraps at ~360px). -->
            <UButton
              :label="directCallee ? 'Cancel call' : 'Cancel'"
              :aria-label="directCallee ? 'Cancel call' : 'Cancel'"
              icon="i-lucide-phone-off"
              color="neutral"
              variant="ghost"
              size="xl"
              class="shrink-0 justify-center rounded-full h-[44px] w-[56px] p-0 sm:h-[48px] sm:w-auto sm:ps-[16px] sm:pe-[20px] gap-[8px] text-sm font-semibold bg-red-600 text-white hover:bg-red-500 active:bg-red-500 active:scale-95 transition-[background-color,scale] duration-150 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
              :ui="{ leadingIcon: 'size-[18px]', label: 'hidden sm:inline' }"
              @click="handleEndCall"
            />
          </div>

          <!-- Group call: share the ticket, or invite contacts -->
          <template v-if="!directCallee">
            <div v-if="call.state.value === 'joining'" class="text-xs text-muted tracking-widest text-center uppercase">
              Connecting...
            </div>
            <div v-else class="w-full max-w-md space-y-3">
              <TicketCreate :ticket="callTicket" :state="call.state.value" />
              <UButton
                block
                variant="outline"
                icon="i-heroicons-user-plus"
                label="Invite a contact"
                :disabled="call.state.value !== 'waiting'"
                @click="inviteModalOpen = true"
              />
            </div>
          </template>
        </div>
      </div>
    </template>

    <!-- ═══════════════════ ACTIVE CALL VIEW ═══════════════════ -->
    <template v-else>
      <!-- Fullscreen target: top bar, tiles and controls together. -->
      <div ref="fullscreen-target" class="flex-1 min-w-0 bg-black relative flex flex-col">
        <!-- Last peer left prompt -->
        <div
          v-if="call.allPeersLeft.value"
          class="absolute inset-0 z-30 flex items-center justify-center bg-black/80"
        >
          <div class="text-center space-y-5">
            <p class="text-sm text-dimmed tracking-wider">Everyone has left</p>
            <div class="flex flex-wrap justify-center gap-3">
              <UButton label="Invite someone" variant="subtle" icon="i-heroicons-user-plus" @click="inviteModalOpen = true" />
              <UButton label="Leave Call" color="primary" variant="solid" size="lg" @click="handleEndCall" />
            </div>
          </div>
        </div>

        <!-- Autoplay policy kept remote audio paused (no gesture since the
             call started, e.g. joined without a mic): ask for one tap. -->
        <button
          v-if="transport.playbackNeedsGesture.value && !call.allPeersLeft.value"
          type="button"
          class="absolute left-1/2 top-16 z-30 -translate-x-1/2 flex items-center gap-2 rounded-full bg-primary px-4 py-2 text-sm font-semibold text-white shadow-lg hover:bg-primary/90 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-white"
          @click="transport.unlockPlayback()"
        >
          <UIcon name="i-lucide-volume-2" class="size-4" />
          Tap to enable sound
        </button>

        <!-- Top bar -->
        <div class="absolute top-0 left-0 right-0 flex justify-between px-4 sm:px-5 py-3 sm:py-4 z-20 bg-gradient-to-b from-black/80 to-transparent">
          <div class="flex min-w-0 items-center gap-4 sm:gap-5">
            <span class="text-xs sm:text-sm font-black tracking-widest text-highlighted">{{ callDuration }}</span>
            <span class="truncate text-[9px] sm:text-[10px] text-dimmed tracking-wider">
              <template v-if="call.peers.value.length === 1">{{ peerLabel(call.peers.value[0]!) }}</template>
              <template v-else>{{ call.peers.value.length }} peer{{ call.peers.value.length !== 1 ? "s" : "" }}</template>
            </span>
          </div>
          <div class="flex items-center gap-3 sm:gap-4">
            <CallConnectionQuality :quality="transport.connectionQuality.value" />
            <span class="hidden sm:inline text-[10px] text-primary tracking-widest font-bold">P2P</span>
            <UButton
              :icon="isFullscreen ? 'i-heroicons-arrows-pointing-in' : 'i-heroicons-arrows-pointing-out'"
              color="neutral"
              variant="ghost"
              size="lg"
              class="size-[40px]"
              :aria-label="isFullscreen ? 'Exit fullscreen' : 'Enter fullscreen'"
              @click="toggleFullscreen"
            />
          </div>
        </div>

        <!-- Video area -->
        <div class="flex-1 min-h-0 relative px-2 pb-2 pt-16 sm:px-3 sm:pb-3 sm:pt-[4.5rem]">
          <!-- Per-peer video grid -->
          <div class="w-full h-full grid gap-2 sm:gap-3" :style="gridStyle">
            <div
              v-for="peer in call.peers.value"
              :key="peer"
              :ref="registerPeerContainerRef(peer)"
              :data-peer-id="peer"
              class="relative min-h-0 bg-black overflow-hidden border-2 flex items-center justify-center"
              :style="{ borderColor: isPeerTroubled(peer) ? 'var(--ui-warning)' : 'var(--ui-border-accented)' }"
            >
              <canvas
                :ref="registerPeerCanvasRef(peer)"
                class="block w-auto h-auto max-w-full max-h-full border-2 border-transparent transition-all duration-200 bg-black"
                :class="{ 'speaking-glow': transport.peerSpeakingMap.value[peer] }"
                @dblclick="toggleFullscreen"
              />
              <!-- Camera off: show who it is instead of a black tile -->
              <div
                v-if="call.peerVideoOff.value[peer]"
                class="absolute inset-0 flex items-center justify-center bg-black pointer-events-none"
              >
                <UAvatar :text="avatarLetter(peerLabel(peer))" size="2xl" />
              </div>
              <span
                class="absolute bottom-1.5 left-2 flex max-w-[70%] items-center gap-1.5 text-[10px] bg-black/70 px-2 py-0.5 transition-colors"
                :class="isPeerSuspect(peer) ? 'text-warning' : 'text-default'"
              >
                <span v-if="isPeerSuspect(peer)" class="suspect-dot" aria-hidden="true" />
                <span class="truncate">{{ peerLabel(peer) }}</span>
              </span>
              <!-- Remote mute / camera-off state (from the peer's control messages) -->
              <div
                v-if="call.peerMuted.value[peer] || call.peerVideoOff.value[peer]"
                class="absolute top-1.5 left-1.5 flex items-center gap-1"
              >
                <span
                  v-if="call.peerMuted.value[peer]"
                  class="size-5 bg-error flex items-center justify-center"
                  title="Muted"
                  aria-label="Muted"
                >
                  <UIcon name="i-lucide-mic-off" class="text-inverted text-[10px]" />
                </span>
                <span
                  v-if="call.peerVideoOff.value[peer]"
                  class="size-5 bg-black/70 flex items-center justify-center"
                  title="Camera off"
                  aria-label="Camera off"
                >
                  <UIcon name="i-heroicons-video-camera-slash" class="text-dimmed text-xs" />
                </span>
              </div>
              <div class="absolute top-1.5 right-1.5 flex items-center gap-1.5">
                <span v-if="transport.activeSpeaker.value === peer" class="text-[8px] text-primary bg-black/70 px-1.5 py-0.5 font-bold tracking-wider">SPEAKER</span>
                <button
                  class="flex items-center justify-center bg-black/70 p-1.5 transition-colors"
                  :class="isPeerStarred(peer) ? 'text-yellow-400' : 'text-dimmed hover:text-yellow-400'"
                  :title="isPeerStarred(peer) ? 'Saved as contact' : 'Save as contact'"
                  :aria-label="isPeerStarred(peer) ? 'Saved as contact' : 'Save as contact'"
                  @click.stop="handleStar(peer)"
                >
                  <UIcon :name="isPeerStarred(peer) ? 'i-heroicons-star-solid' : 'i-heroicons-star'" class="text-base" />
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
            <span class="text-[10px] text-dimmed">Waiting for peers...</span>
          </div>

          <!-- Self view: compact on phones, collapsible to a pill so it never
               hides the remote video. -->
          <button
            v-if="selfViewCollapsed"
            class="absolute bottom-4 right-4 sm:bottom-5 sm:right-5 z-10 flex items-center gap-1.5 border-2 border-(--ui-border-accented) bg-black/80 px-2 py-1 text-[9px] font-bold tracking-wider text-primary"
            aria-label="Show self view"
            @click="selfViewCollapsed = false"
          >
            <UIcon :name="media.audioMuted.value ? 'i-lucide-mic-off' : 'i-heroicons-video-camera'" :class="media.audioMuted.value ? 'text-error' : ''" />
            YOU
          </button>
          <div
            v-show="!selfViewCollapsed"
            class="absolute bottom-4 right-4 sm:bottom-5 sm:right-5 w-[96px] aspect-[3/4] sm:w-[208px] sm:aspect-video bg-black border-2 border-(--ui-border-accented) overflow-hidden z-10"
          >
            <div v-if="!media.localStream.value" class="absolute inset-0 flex items-center justify-center bg-black">
              <UIcon name="i-heroicons-video-camera" class="text-lg text-dimmed" />
            </div>
            <video ref="local-video" autoplay muted playsinline class="w-full h-full object-cover sm:object-contain bg-black" />
            <CallSelfVideoOverlay :audio-muted="media.audioMuted.value" :video-muted="media.videoMuted.value" />
            <span class="absolute bottom-1 left-1.5 sm:bottom-1.5 sm:left-2.5 text-[8px] sm:text-[9px] text-primary bg-black/70 px-1.5 sm:px-2 py-0.5 font-bold tracking-wider">You</span>
            <button
              class="absolute top-1 left-1 flex items-center justify-center bg-black/70 p-1 text-dimmed hover:text-highlighted z-30"
              aria-label="Hide self view"
              @click="selfViewCollapsed = true"
            >
              <UIcon name="i-heroicons-chevron-double-down" class="text-xs" />
            </button>
          </div>
        </div>

        <!-- Controls -->
        <!-- Floating dock; the mic level is drawn as a halo on the mic button. -->
        <div class="shrink-0 relative z-20 flex justify-center px-[6px] pt-[2px] pb-[10px] sm:px-5 sm:pt-1 sm:pb-[18px]">
          <CallControls
            :audio-muted="media.audioMuted.value"
            :mic-level="media.micLevel.value"
            :video-muted="media.videoMuted.value"
            :chat-open="chatOpen"
            :can-share-connection="!!callTicket"
            :microphones="media.microphones.value"
            :cameras="media.cameras.value"
            :selected-mic="media.selectedMic.value"
            :selected-camera="media.selectedCamera.value"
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
            @flip-camera="flipCamera"
            @set-audio-route="setAudioRoute"
          />
        </div>
      </div>

      <!-- Chat sidebar: overlay on mobile, side panel on desktop -->
      <ChatSidebar
        v-if="chatOpen"
        :messages="chat.messages.value"
        :display-name="call.displayName.value"
        :peer-names="call.peerNames.value"
        @send="handleSendChat"
        @close="chatOpen = false"
      />

      <ConnectionShareModal
        v-model:open="shareModalOpen"
        :ticket="callTicket"
        title="SHARE CALL TICKET"
        description="Anyone with this ticket can join the call: scan the QR code or paste the ticket in Join Call."
      />
    </template>

    <InviteContactModal v-model:open="inviteModalOpen" />
  </div>
</template>

<style scoped>
.suspect-dot {
  width: 5px;
  height: 5px;
  background: var(--ui-warning);
  animation: call-suspect-pulse 1.4s ease-in-out infinite;
}

@keyframes call-suspect-pulse {
  0%, 100% { opacity: 0.35; }
  50% { opacity: 1; }
}

.ring-pulse {
  border-radius: 9999px;
  animation: call-ring-pulse 1.6s ease-out infinite;
}

@keyframes call-ring-pulse {
  0% { box-shadow: 0 0 0 0 color-mix(in oklab, var(--ui-primary) 60%, transparent); }
  100% { box-shadow: 0 0 0 22px color-mix(in oklab, var(--ui-primary) 0%, transparent); }
}
</style>
