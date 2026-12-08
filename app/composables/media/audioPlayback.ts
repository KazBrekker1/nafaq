import { ref } from "vue";
import { useSettings } from "~/composables/useSettings";
import {
  NETWORK_SAMPLE_RATE,
  PLAYBACK_PROCESSOR_NAME,
  playbackWorkletSource,
  type PlayoutReport,
} from "~/utils/jitterBuffer";
import {
  createAudioContext,
  ensureReceiveRun,
  keepContextRunning,
  peerMediaStates,
  peerStateIfInCall,
  resumeWithTimeout,
  rxStats,
  type PeerMediaState,
} from "./shared";
import type { MixedAudioPeer } from "./wsFraming";

// Remote audio: Rust mixes every peer into one 20 ms stream (0x16), played by
// a single worklet (jitter buffer). Speaking / active-speaker detection uses
// the per-peer levels Rust sends along, so no PCM is scanned here.
//
// Output path: mixed worklet → master gain → MediaStreamAudioDestinationNode →
// hidden <audio autoplay playsinline>. Playing through a media element gives
// the WebView's voice processing (Chromium/WebKit WebRTC APM) an echo
// reference for the mic's echo cancellation; AudioContext.destination alone
// doesn't on most platforms. Falls back to ctx.destination when
// createMediaStreamDestination is missing, or while the element is blocked
// by autoplay policy (until the next user gesture).

export const activeSpeaker = ref<string | null>(null);
export const peerSpeakingMap = ref<Record<string, boolean>>({});
/** True while remote audio can't play until a user gesture (WebKit/Android
 *  autoplay policy, e.g. joining with the mic unavailable). The call page
 *  shows a "Tap to enable sound" prompt that calls `unlockPlayback()`. */
export const playbackNeedsGesture = ref(false);

/** On the 0x16 rms scale (0..255); speech lands around 15..255. */
const SPEAKING_RMS_THRESHOLD = 15;
const SPEAKING_DEBOUNCE_MS = 300;
const ACTIVE_SPEAKER_INTERVAL_MS = 300;
const ACTIVE_SPEAKER_SWITCH_THRESHOLD = 1.5;
const ACTIVE_SPEAKER_MIN_DURATION_MS = 500;
const ACTIVE_SPEAKER_SILENCE_MS = 1000;
/** Playout reports older than this are not trusted for A/V sync. */
const PLAYOUT_REPORT_MAX_AGE_S = 0.25;

type SinkCapable = { setSinkId?: (sinkId: string) => Promise<void> };

let playbackCtx: AudioContext | null = null;
let disposePlaybackKeepAlive: (() => void) | null = null;
let playbackWorkletLoaded: Promise<boolean> | null = null;
let activeSpeakerInterval: ReturnType<typeof setInterval> | null = null;
let masterGain: GainNode | null = null;
let mixedAudioNode: AudioWorkletNode | null = null;
let mixedPlayout: PlayoutReport | null = null;
let streamDest: MediaStreamAudioDestinationNode | null = null;
let outputEl: HTMLAudioElement | null = null;
let outputRoutedToElement = false;
let removeOutputGestureRetry: (() => void) | null = null;

// Route remote audio to Settings → speaker where the WebView supports it:
// on the hidden output element when that's in use, else on the context.
export function applyPreferredSpeaker({ onlyIfSet = false } = {}) {
  const sinkId = useSettings().settings.value.preferredSpeaker ?? "";
  if (onlyIfSet && !sinkId) return;
  const targets: SinkCapable[] = [];
  if (outputEl) targets.push(outputEl as unknown as SinkCapable);
  if (playbackCtx) targets.push(playbackCtx as unknown as SinkCapable);
  const target = targets.find((t) => typeof t.setSinkId === "function");
  target?.setSinkId!(sinkId).catch((e) => {
    console.warn("[transport] setSinkId failed:", e);
  });
}

function routeOutput(toElement: boolean) {
  if (!playbackCtx || !masterGain) return;
  if (toElement && !streamDest) return;
  try { masterGain.disconnect(); } catch {}
  masterGain.connect(toElement ? streamDest! : playbackCtx.destination);
  outputRoutedToElement = toElement;
}

function clearOutputGestureRetry() {
  removeOutputGestureRetry?.();
  removeOutputGestureRetry = null;
}

async function playOutputElement() {
  const el = outputEl;
  if (!el) return;
  try {
    await el.play();
    if (el === outputEl && !outputRoutedToElement) routeOutput(true);
  } catch (e) {
    if (el !== outputEl) return;
    // Autoplay policy: play directly (no AEC reference) until a gesture
    // lets the element start, rather than staying silent.
    console.warn("[transport] Playback element blocked; using AudioContext output until a gesture", e);
    if (outputRoutedToElement) routeOutput(false);
    if (removeOutputGestureRetry) return;
    const retry = () => {
      clearOutputGestureRetry();
      void playOutputElement();
    };
    document.addEventListener("click", retry, { once: true });
    document.addEventListener("touchstart", retry, { once: true, passive: true });
    removeOutputGestureRetry = () => {
      document.removeEventListener("click", retry);
      document.removeEventListener("touchstart", retry);
    };
  }
}

function setupOutput(ctx: AudioContext) {
  masterGain = ctx.createGain();
  masterGain.gain.value = 1;
  if (typeof ctx.createMediaStreamDestination === "function" && typeof document !== "undefined") {
    try {
      streamDest = ctx.createMediaStreamDestination();
      const el = document.createElement("audio");
      el.autoplay = true;
      el.setAttribute("playsinline", "");
      (el as HTMLAudioElement & { playsInline?: boolean }).playsInline = true;
      el.style.display = "none";
      el.srcObject = streamDest.stream;
      document.body.appendChild(el);
      outputEl = el;
      routeOutput(true);
      void playOutputElement();
      return;
    } catch (e) {
      console.warn("[transport] MediaStream playback output unavailable; using AudioContext output", e);
      teardownOutputElement();
    }
  }
  masterGain.connect(ctx.destination);
  outputRoutedToElement = false;
}

function teardownOutputElement() {
  clearOutputGestureRetry();
  if (outputEl) {
    try { outputEl.pause(); } catch {}
    outputEl.srcObject = null;
    outputEl.remove();
    outputEl = null;
  }
  if (streamDest) {
    try { streamDest.disconnect(); } catch {}
    streamDest = null;
  }
  outputRoutedToElement = false;
}

export async function ensurePlaybackContext(token: number) {
  if (!playbackCtx) {
    playbackCtx = createAudioContext(NETWORK_SAMPLE_RATE);
    const ctx = playbackCtx;
    ctx.addEventListener("statechange", () => {
      if (ctx === playbackCtx) playbackNeedsGesture.value = ctx.state !== "running" && ctx.state !== "closed";
    });
    setupOutput(playbackCtx);
    applyPreferredSpeaker({ onlyIfSet: true });
    const keepAlive = keepContextRunning(playbackCtx, "playback");
    disposePlaybackKeepAlive = keepAlive.dispose;
    const resumed = await resumeWithTimeout(playbackCtx);
    ensureReceiveRun(token);
    playbackNeedsGesture.value = !resumed;
    if (!resumed) {
      console.warn("[transport] Playback AudioContext resume deferred until user interaction");
      keepAlive.resumeOnGesture();
    }
  } else if (playbackCtx.state !== "running") {
    await resumeWithTimeout(playbackCtx);
    ensureReceiveRun(token);
  }

  if (!playbackWorkletLoaded) {
    const ctx = playbackCtx;
    const blobUrl = URL.createObjectURL(
      new Blob([playbackWorkletSource()], { type: "application/javascript" }),
    );
    playbackWorkletLoaded = ctx.audioWorklet.addModule(blobUrl)
      .then(() => true)
      .catch((error) => {
        console.warn("[transport] Playback worklet failed to load", error);
        return false;
      })
      .finally(() => URL.revokeObjectURL(blobUrl));
  }
  const workletLoaded = await playbackWorkletLoaded;
  ensureReceiveRun(token);
  if (!workletLoaded) {
    playbackWorkletLoaded = null;
    throw new Error("Audio playback worklet unavailable");
  }
}

/** Sender timestamp (µs) of the audio this peer is playing right now, or
 *  null when unknown (not playing, refilling, or reports are stale). Audio
 *  and video timestamps share the sender's clock, so video frames can be
 *  scheduled against it. The mix plays on Rust's clock: the peer's offset
 *  from its latest mixed frame maps one onto the other. */
export function getPeerAudioPlayoutUs(peerId: string): number | null {
  const ctx = playbackCtx;
  const report = mixedPlayout;
  const offsetUs = peerMediaStates.get(peerId)?.audioOffsetUs;
  if (!ctx || ctx.state !== "running" || !report || !report.playing || offsetUs == null) return null;
  const age = ctx.currentTime - report.at;
  if (age < 0 || age > PLAYOUT_REPORT_MAX_AGE_S) return null;
  const outputLatency = (ctx.outputLatency || 0) + (ctx.baseLatency || 0);
  return report.playoutUs + offsetUs + (age - outputLatency) * 1e6;
}

function ensureMixedAudioNode(ctx: AudioContext) {
  if (mixedAudioNode) return mixedAudioNode;
  const node = new AudioWorkletNode(ctx, PLAYBACK_PROCESSOR_NAME, {
    numberOfInputs: 0,
    numberOfOutputs: 1,
    outputChannelCount: [1],
  });
  node.connect(masterGain ?? ctx.destination);
  node.port.onmessage = (event: MessageEvent<PlayoutReport>) => {
    mixedPlayout = event.data;
  };
  mixedAudioNode = node;
  return node;
}

function releaseMixedAudioNode() {
  if (mixedAudioNode) {
    try { mixedAudioNode.disconnect(); } catch {}
    mixedAudioNode.port.onmessage = null;
    mixedAudioNode.port.close();
    mixedAudioNode = null;
  }
  mixedPlayout = null;
}

export function releasePeerAudio(peerState: PeerMediaState) {
  peerState.audioOffsetUs = null;
  peerState.speaking = false;
  peerState.lastAudioRms = 0;
}

export function updateSpeakingMap() {
  const newMap: Record<string, boolean> = {};
  for (const [id, state] of peerMediaStates) {
    if (state.speaking) newMap[id] = true;
  }
  peerSpeakingMap.value = newMap;
}

function notePeerLevel(peer: MixedAudioPeer, mixTsUs: number, now: number): boolean {
  const peerState = peerStateIfInCall(peer.peerId);
  if (!peerState) return false;
  peerState.audioOffsetUs = peer.tsUs - mixTsUs;
  peerState.lastAudioAt = now;
  peerState.lastAudioRms = 0.7 * peerState.lastAudioRms + 0.3 * peer.rms;
  const wasSpeaking = peerState.speaking;
  if (peer.rms >= SPEAKING_RMS_THRESHOLD) {
    if (!peerState.speaking) {
      peerState.speaking = true;
      peerState.speakingSince = now;
    }
    peerState.lastSpeakingTime = now;
  } else if (peerState.speaking && now - peerState.lastSpeakingTime > SPEAKING_DEBOUNCE_MS) {
    peerState.speaking = false;
  }
  return peerState.speaking !== wasSpeaking;
}

/** One 0x16 frame: the 20 ms mix to play, and the levels of the peers in it. */
export function handleMixedAudio(mixTsUs: number, peers: MixedAudioPeer[], pcm: Int16Array) {
  const now = Date.now();
  let speakingChanged = false;
  for (const peer of peers) speakingChanged = notePeerLevel(peer, mixTsUs, now) || speakingChanged;
  // Only touch reactive state on an actual change — this runs 50x/s.
  if (speakingChanged) updateSpeakingMap();

  // Before the context runs (no user gesture yet, OS interruption) nothing
  // drains the jitter buffer: don't queue audio that would play late.
  if (!playbackCtx || playbackCtx.state !== "running" || pcm.length === 0) return;
  const samples = new Float32Array(pcm.length);
  for (let i = 0; i < pcm.length; i++) samples[i] = pcm[i]! / 32768;
  // 48 kHz PCM; the worklet resamples if the context runs at another rate.
  ensureMixedAudioNode(playbackCtx).port.postMessage({ pcm: samples, tsUs: mixTsUs }, [samples.buffer]);
  rxStats.audioPlayed++;
}

export function startActiveSpeakerDetection() {
  if (activeSpeakerInterval) return;
  activeSpeakerInterval = setInterval(() => {
    const now = Date.now();
    let loudest: string | null = null;
    let loudestRms = 0;
    let speakingChanged = false;

    for (const [peerId, state] of peerMediaStates) {
      // Speaking state is otherwise only updated per mixed frame, and a
      // peer gone quiet is simply absent from them (Rust sends nothing for
      // silence), so it would stay "speaking" and keep its level forever.
      if (now - state.lastAudioAt > ACTIVE_SPEAKER_INTERVAL_MS) {
        state.lastAudioRms *= 0.5;
        if (state.speaking && now - state.lastSpeakingTime > SPEAKING_DEBOUNCE_MS) {
          state.speaking = false;
          speakingChanged = true;
        }
      }
      if (state.lastAudioRms > loudestRms) {
        loudestRms = state.lastAudioRms;
        loudest = peerId;
      }
    }
    if (speakingChanged) updateSpeakingMap();

    const current = activeSpeaker.value;
    const currentState = current ? peerMediaStates.get(current) : null;
    // Background noise alone never makes someone the speaker.
    const loudestAudible = loudest !== null && loudestRms > SPEAKING_RMS_THRESHOLD;
    let shouldSwitch = false;

    if (!current) {
      shouldSwitch = loudestAudible;
    } else if (currentState) {
      const currentSilent = now - currentState.lastSpeakingTime > ACTIVE_SPEAKER_SILENCE_MS;
      if (currentSilent && loudest !== current) {
        shouldSwitch = loudestAudible;
      } else if (loudest && loudest !== current) {
        const louderEnough = loudestRms > currentState.lastAudioRms * ACTIVE_SPEAKER_SWITCH_THRESHOLD;
        const loudestState = peerMediaStates.get(loudest);
        const speakingLongEnough = loudestState &&
          loudestState.speaking &&
          (now - loudestState.speakingSince) >= ACTIVE_SPEAKER_MIN_DURATION_MS;
        shouldSwitch = louderEnough && !!speakingLongEnough;
      }
    }

    if (shouldSwitch && loudest) {
      activeSpeaker.value = loudest;
    }
  }, ACTIVE_SPEAKER_INTERVAL_MS);
}

/** Must run inside a user-gesture handler (click/tap). */
export function unlockPlayback() {
  if (playbackCtx && playbackCtx.state !== "running" && playbackCtx.state !== "closed") {
    playbackCtx.resume().catch(() => {});
  }
  void playOutputElement();
}

// Releases the mixed playback node, per-peer levels and the context itself.
export async function closePlayback() {
  playbackNeedsGesture.value = false;
  for (const [, state] of peerMediaStates) releasePeerAudio(state);
  releaseMixedAudioNode();
  teardownOutputElement();
  if (masterGain) {
    try { masterGain.disconnect(); } catch {}
    masterGain = null;
  }
  disposePlaybackKeepAlive?.();
  disposePlaybackKeepAlive = null;
  if (playbackCtx) {
    await playbackCtx.close().catch(() => {});
    playbackCtx = null;
    // The worklet module belongs to the closed context.
    playbackWorkletLoaded = null;
  }
  if (activeSpeakerInterval) {
    clearInterval(activeSpeakerInterval);
    activeSpeakerInterval = null;
  }
}

export function resetSpeakers() {
  activeSpeaker.value = null;
  peerSpeakingMap.value = {};
}

/** For diagnostics: the playback context's state, or "none". */
export function playbackContextState(): string {
  return playbackCtx?.state ?? "none";
}
