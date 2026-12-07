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

// Remote audio: one playback worklet (jitter buffer) per peer, plus speaking /
// active-speaker detection from the decoded PCM levels.
//
// Output path: peer gains → master gain → MediaStreamAudioDestinationNode →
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

const SPEAKING_RMS_THRESHOLD = 0.015;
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
 *  scheduled against it. */
export function getPeerAudioPlayoutUs(peerId: string): number | null {
  const ctx = playbackCtx;
  const report = peerMediaStates.get(peerId)?.audioPlayout;
  if (!ctx || ctx.state !== "running" || !report || !report.playing) return null;
  const age = ctx.currentTime - report.at;
  if (age < 0 || age > PLAYOUT_REPORT_MAX_AGE_S) return null;
  const outputLatency = (ctx.outputLatency || 0) + (ctx.baseLatency || 0);
  return report.playoutUs + (age - outputLatency) * 1e6;
}

function ensurePeerAudioNode(peerState: PeerMediaState) {
  if (!playbackCtx || peerState.audioNode) return;
  const node = new AudioWorkletNode(playbackCtx, PLAYBACK_PROCESSOR_NAME, {
    numberOfInputs: 0,
    numberOfOutputs: 1,
    outputChannelCount: [1],
  });
  const gain = playbackCtx.createGain();
  gain.gain.value = 1;
  node.connect(gain);
  gain.connect(masterGain ?? playbackCtx.destination);
  node.port.onmessage = (event: MessageEvent<PlayoutReport>) => {
    peerState.audioPlayout = event.data;
  };
  peerState.audioNode = node;
  peerState.audioGainNode = gain;
}

export function releasePeerAudio(peerState: PeerMediaState) {
  if (peerState.audioNode) {
    try { peerState.audioNode.disconnect(); } catch {}
    peerState.audioNode.port.onmessage = null;
    peerState.audioNode.port.close();
    peerState.audioNode = null;
  }
  peerState.audioPlayout = null;
  if (peerState.audioGainNode) {
    try { peerState.audioGainNode.disconnect(); } catch {}
    peerState.audioGainNode = null;
  }
}

export function updateSpeakingMap() {
  const newMap: Record<string, boolean> = {};
  for (const [id, state] of peerMediaStates) {
    if (state.speaking) newMap[id] = true;
  }
  peerSpeakingMap.value = newMap;
}

export function handleIncomingPcm(peerId: string, tsUs: number, pcm: Int16Array) {
  if (!playbackCtx || pcm.length === 0) return;
  const peerState = peerStateIfInCall(peerId);
  if (!peerState) return;

  const samples = new Float32Array(pcm.length);
  let sum = 0;
  for (let i = 0; i < pcm.length; i++) {
    const sample = pcm[i]! / 32768;
    samples[i] = sample;
    sum += sample * sample;
  }

  // Before the context runs (no user gesture yet, OS interruption) nothing
  // drains the jitter buffer: don't queue audio that would play late.
  if (playbackCtx.state === "running") {
    ensurePeerAudioNode(peerState);
    // 48 kHz PCM; the worklet resamples if the context runs at another rate.
    peerState.audioNode?.port.postMessage({ pcm: samples, tsUs }, [samples.buffer]);
    if (peerState.audioNode) rxStats.audioPlayed++;
  }

  const rms = Math.sqrt(sum / pcm.length);
  const now = Date.now();
  peerState.lastAudioAt = now;
  peerState.lastAudioRms = 0.7 * peerState.lastAudioRms + 0.3 * rms;

  const wasSpeaking = peerState.speaking;
  if (rms > SPEAKING_RMS_THRESHOLD) {
    if (!peerState.speaking) {
      peerState.speaking = true;
      peerState.speakingSince = now;
    }
    peerState.lastSpeakingTime = now;
  } else if (peerState.speaking && now - peerState.lastSpeakingTime > SPEAKING_DEBOUNCE_MS) {
    peerState.speaking = false;
  }

  // Only touch reactive state on an actual change — this runs 50x/s per peer.
  if (peerState.speaking !== wasSpeaking) updateSpeakingMap();
}

export function startActiveSpeakerDetection() {
  if (activeSpeakerInterval) return;
  activeSpeakerInterval = setInterval(() => {
    const now = Date.now();
    let loudest: string | null = null;
    let loudestRms = 0;
    let speakingChanged = false;

    for (const [peerId, state] of peerMediaStates) {
      // Speaking state is otherwise only updated per packet, so a peer
      // whose audio stops mid-word (muted, stalled, paused) would stay
      // "speaking" and keep its level forever.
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

// Releases every peer's playback nodes and the playback context itself.
/** Must run inside a user-gesture handler (click/tap). */
export function unlockPlayback() {
  if (playbackCtx && playbackCtx.state !== "running" && playbackCtx.state !== "closed") {
    playbackCtx.resume().catch(() => {});
  }
  void playOutputElement();
}

export async function closePlayback() {
  playbackNeedsGesture.value = false;
  for (const [, state] of peerMediaStates) releasePeerAudio(state);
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
