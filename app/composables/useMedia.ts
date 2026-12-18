import { invoke } from "@tauri-apps/api/core";
import { readonly, ref, shallowRef, watch, type Ref } from "vue";
import {
  captureMicLevel,
  setCaptureAudioMuted,
  setCaptureVideoMuted,
} from "./media/capture";
import { applyPreferredSpeaker } from "./media/audioPlayback";
import { micLevelFromRms } from "./media/shared";
import { androidBridge, type AndroidAudioRoute } from "~/utils/androidBridge";
import { isAndroidDevice, isMobileDevice } from "~/utils/platform";

export interface MediaDevice {
  deviceId: string;
  label: string;
}

const MEDIA_API_UNAVAILABLE = "Camera/mic API unavailable in this webview. On macOS, ensure the app has camera & microphone permissions.";
const MIC_LEVEL_INTERVAL_MS = 66;

// Singleton state — shared across lobby and call pages
const localStream = shallowRef<MediaStream | null>(null);
const cameras = ref<MediaDevice[]>([]);
const microphones = ref<MediaDevice[]>([]);
const speakers = ref<MediaDevice[]>([]);
const selectedCamera = ref("");
const selectedMic = ref("");
const selectedSpeaker = ref("");
const facingMode = ref<"user" | "environment">("user");
const micLevel = ref(0);
const audioMuted = ref(false);
const videoMuted = ref(false);
const error = ref<string | null>(null);

const canPickSpeaker = typeof window !== "undefined" && (
  "setSinkId" in (globalThis.AudioContext?.prototype ?? {})
  || "setSinkId" in (globalThis.HTMLMediaElement?.prototype ?? {})
);

const isAndroidPlatformRef = ref(isAndroidDevice());
const isAndroidPlatform: Readonly<Ref<boolean>> = readonly(isAndroidPlatformRef);
const androidAudioRoute = ref<AndroidAudioRoute>("earpiece");
const hasBluetoothAudio = ref(false);

let micLevelTimer: ReturnType<typeof setInterval> | null = null;
let audioContext: AudioContext | null = null;

// Monotonic token for preview attempts: startPreview checks it after every
// await, so a stopPreview (or newer startPreview) landing mid-getUserMedia /
// mid-enumerateDevices makes the stale attempt stop its stream and bail
// before it can install a stream, a level timer or an AudioContext.
let previewToken = 0;

// Facing mode requested by flipCamera when no device id is known for it.
let preferredFacing: "user" | "environment" | null = null;

let prefsSeeded = false;
let prefsPromise: Promise<void> | null = null;
let captureLevelWatchStarted = false;
let deviceChangeListenerAttached = false;
let deviceChangeHandler: (() => void) | null = null;

function seedPrefsFromSettings() {
  const { settings } = useSettings();
  if (!selectedCamera.value && settings.value.preferredCamera) selectedCamera.value = settings.value.preferredCamera;
  if (!selectedMic.value && settings.value.preferredMic) selectedMic.value = settings.value.preferredMic;
  if (!selectedSpeaker.value && settings.value.preferredSpeaker) selectedSpeaker.value = settings.value.preferredSpeaker;
}

// Persisted device preferences load asynchronously; wait for them once so
// the first preview doesn't open the default camera/mic instead.
function ensurePrefsLoaded(): Promise<void> {
  prefsPromise ??= (async () => {
    const settingsStore = useSettings();
    try {
      await (settingsStore as unknown as { ensureLoaded?: () => Promise<void> }).ensureLoaded?.();
    } catch (e) {
      console.warn("[media] settings load failed:", e);
    }
    seedPrefsFromSettings();
  })();
  return prefsPromise;
}

function isConstraintFailure(e: unknown) {
  const name = e instanceof DOMException || e instanceof Error ? e.name : "";
  return name === "OverconstrainedError" || name === "NotFoundError";
}

function stopMicLevelMonitor() {
  if (micLevelTimer !== null) {
    clearInterval(micLevelTimer);
    micLevelTimer = null;
  }
  if (audioContext) {
    audioContext.close().catch(() => {});
    audioContext = null;
  }
}

// Lobby / pre-capture meter. During a call the capture worklet reports the
// level itself (captureMicLevel), and this analyser context is closed.
function startMicLevelMonitor(stream: MediaStream) {
  stopMicLevelMonitor();
  if (captureMicLevel.value !== null || stream.getAudioTracks().length === 0) return;
  try {
    const ctx = new AudioContext();
    audioContext = ctx;
    const source = ctx.createMediaStreamSource(stream);
    const analyser = ctx.createAnalyser();
    analyser.fftSize = 512;
    source.connect(analyser);
    const samples = new Float32Array(analyser.fftSize);
    // ~15 Hz is plenty for a level meter.
    const update = () => {
      analyser.getFloatTimeDomainData(samples);
      let sum = 0;
      for (let i = 0; i < samples.length; i++) sum += samples[i]! * samples[i]!;
      const level = audioMuted.value ? 0 : micLevelFromRms(Math.sqrt(sum / samples.length));
      if (level !== micLevel.value) micLevel.value = level;
    };
    update();
    micLevelTimer = setInterval(update, MIC_LEVEL_INTERVAL_MS);
  } catch (e) {
    console.warn("[media] Mic level monitor failed:", e);
    stopMicLevelMonitor();
  }
}

function startCaptureLevelWatch() {
  if (captureLevelWatchStarted) return;
  captureLevelWatchStarted = true;
  watch(captureMicLevel, (level) => {
    if (level !== null) {
      // Capture is running: one mic pipeline is enough.
      if (audioContext) stopMicLevelMonitor();
      micLevel.value = level;
    } else if (localStream.value && !audioContext) {
      startMicLevelMonitor(localStream.value);
    } else if (!localStream.value) {
      micLevel.value = 0;
    }
  });
}

export function useMedia() {
  // Seed from whatever is loaded already; startPreview waits for the rest.
  if (!prefsSeeded) {
    prefsSeeded = true;
    seedPrefsFromSettings();
    void ensurePrefsLoaded();
  }
  startCaptureLevelWatch();

  async function enumerateDevices() {
    if (!navigator.mediaDevices?.enumerateDevices) {
      error.value = MEDIA_API_UNAVAILABLE;
      return;
    }
    try {
      const devices = await navigator.mediaDevices.enumerateDevices();
      cameras.value = devices
        .filter((d) => d.kind === "videoinput")
        .map((d) => ({ deviceId: d.deviceId, label: d.label || `Camera ${d.deviceId.slice(0, 8)}` }));
      microphones.value = devices
        .filter((d) => d.kind === "audioinput")
        .map((d) => ({ deviceId: d.deviceId, label: d.label || `Mic ${d.deviceId.slice(0, 8)}` }));
      speakers.value = devices
        .filter((d) => d.kind === "audiooutput")
        .map((d) => ({ deviceId: d.deviceId, label: d.label || `Speaker ${d.deviceId.slice(0, 8)}` }));
      const firstCamera = cameras.value[0];
      const firstMic = microphones.value[0];
      if (!selectedCamera.value && firstCamera) selectedCamera.value = firstCamera.deviceId;
      if (!selectedMic.value && firstMic) selectedMic.value = firstMic.deviceId;
    } catch (e: unknown) {
      error.value = `Device enumeration failed: ${e instanceof Error ? e.message : String(e)}`;
    }
  }

  if (!deviceChangeListenerAttached && typeof navigator !== "undefined" && navigator.mediaDevices?.addEventListener) {
    deviceChangeListenerAttached = true;
    deviceChangeHandler = () => {
      void enumerateDevices();
    };
    navigator.mediaDevices.addEventListener("devicechange", deviceChangeHandler);
  }

  // Stops the current stream and meter without touching mute state (a
  // device switch must not unmute the user).
  function releasePreview() {
    localStream.value?.getTracks().forEach((t) => t.stop());
    localStream.value = null;
    stopMicLevelMonitor();
    micLevel.value = 0;
  }

  async function runPreview(releaseCamera: boolean): Promise<{ gotVideo: boolean; cancelled: boolean }> {
    error.value = null;

    if (!navigator.mediaDevices?.getUserMedia) {
      error.value = MEDIA_API_UNAVAILABLE;
      return { gotVideo: false, cancelled: false };
    }

    const token = ++previewToken;
    const stale = () => token !== previewToken;
    await ensurePrefsLoaded();
    if (stale()) return { gotVideo: false, cancelled: true };
    if (releaseCamera) localStream.value?.getVideoTracks().forEach((t) => t.stop());

    // Capture is downscaled to at most 640x360 @ 12 fps before encoding;
    // asking for more only burns camera/CPU (notably on Android).
    const videoBase: MediaTrackConstraints = {
      width: { ideal: 640 },
      height: { ideal: 360 },
      frameRate: { ideal: 15, max: 30 },
    };
    // Remote audio plays through a media element (echo reference), so ask
    // for the platform's voice processing explicitly.
    const audioBase: MediaTrackConstraints = {
      echoCancellation: true,
      noiseSuppression: true,
      autoGainControl: true,
      channelCount: 1,
    };
    const facing = selectedCamera.value ? null : preferredFacing;
    const videoWithDevice: MediaTrackConstraints = {
      ...videoBase,
      ...(selectedCamera.value
        ? { deviceId: { exact: selectedCamera.value } }
        : facing ? { facingMode: { ideal: facing } } : {}),
    };
    const audioWithDevice: MediaTrackConstraints = {
      ...audioBase,
      ...(selectedMic.value ? { deviceId: { exact: selectedMic.value } } : {}),
    };

    // A remembered device can be gone (unplugged USB/BT) or have a rotated
    // id (WebKit, Android): retry without the device id instead of dropping
    // the call to audio-only or failing capture.
    async function getUserMediaWithFallback(video: boolean) {
      try {
        return await navigator.mediaDevices.getUserMedia({
          video: video ? videoWithDevice : false,
          audio: audioWithDevice,
        });
      } catch (e) {
        if (!isConstraintFailure(e)) throw e;
        console.warn("[media] Preferred device unavailable; using the default", e);
        return await navigator.mediaDevices.getUserMedia({
          video: video ? { ...videoBase, ...(facing ? { facingMode: { ideal: facing } } : {}) } : false,
          audio: audioBase,
        });
      }
    }

    // Android WebView holds the camera HAL for ~500ms after release;
    // retry with backoff to avoid "NotReadableError" during handoff.
    let stream: MediaStream | null = null;
    for (let attempt = 0; attempt < 3; attempt++) {
      try {
        stream = await getUserMediaWithFallback(true);
        break;
      } catch (e: unknown) {
        if (stale()) return { gotVideo: false, cancelled: true };
        const name = e instanceof DOMException || e instanceof Error ? e.name : "";
        if (name === "NotReadableError" && attempt < 2) {
          await new Promise((r) => setTimeout(r, 500 * (attempt + 1)));
          if (stale()) return { gotVideo: false, cancelled: true };
          continue;
        }
        try {
          stream = await getUserMediaWithFallback(false);
          if (!stale()) error.value = "Camera unavailable — audio only.";
        } catch {
          if (!stale()) error.value = `Camera/mic access failed: ${e instanceof Error ? e.message : String(e)}`;
          return { gotVideo: false, cancelled: stale() };
        }
        break;
      }
    }

    if (!stream) return { gotVideo: false, cancelled: stale() };
    if (stale()) {
      // Superseded while getUserMedia was in flight — release the capture.
      stream.getTracks().forEach((t) => t.stop());
      return { gotVideo: false, cancelled: true };
    }

    releasePreview();
    localStream.value = stream;
    // Android: ensure call foreground service is running once mic permission is granted.
    try {
      androidBridge()?.ensureCallServiceRunning?.();
    } catch (e) {
      console.warn("[media] ensureCallServiceRunning failed:", e);
    }
    // Remember what was actually opened (fallbacks may differ from the pick).
    const videoSettings = stream.getVideoTracks()[0]?.getSettings();
    const videoId = videoSettings?.deviceId;
    const audioId = stream.getAudioTracks()[0]?.getSettings().deviceId;
    if (videoId) selectedCamera.value = videoId;
    if (audioId) selectedMic.value = audioId;
    if (videoSettings?.facingMode === "environment" || videoSettings?.facingMode === "user") {
      facingMode.value = videoSettings.facingMode;
    } else if (preferredFacing) {
      facingMode.value = preferredFacing;
    } else {
      facingMode.value = "user";
    }
    applyMuteState();

    await enumerateDevices();
    if (stale() || localStream.value !== stream) {
      // stopPreview ran during enumeration: it already stopped this stream.
      stream.getTracks().forEach((t) => t.stop());
      return { gotVideo: false, cancelled: true };
    }
    startMicLevelMonitor(stream);
    return { gotVideo: stream.getVideoTracks().length > 0, cancelled: false };
  }

  /** Returns whether a stream with video was acquired. `releaseCamera` stops
   *  the current camera first — Android's camera HAL won't open a second one
   *  while it's held (NotReadableError). */
  async function startPreview({ releaseCamera = false }: { releaseCamera?: boolean } = {}) {
    return (await runPreview(releaseCamera)).gotVideo;
  }

  // Mid-call device switch. Desktop keeps the old stream until the new one
  // is up; Android must release the camera first. If the new device can't
  // be opened (or only audio comes back), go back to the previous one
  // rather than leaving the call on a dead or missing camera.
  async function switchDevice(kind: "camera" | "mic", deviceId: string) {
    const selected = kind === "camera" ? selectedCamera : selectedMic;
    const previous = selected.value;
    selected.value = deviceId;
    if (kind === "camera") preferredFacing = null;
    if (!localStream.value) return;
    const releaseCamera = kind === "camera" || isAndroidDevice();
    const hadVideo = localStream.value.getVideoTracks().length > 0;
    const { gotVideo, cancelled } = await runPreview(releaseCamera);
    if (!cancelled && hadVideo && !gotVideo && previous !== deviceId) {
      const failure = error.value;
      selected.value = previous;
      const rollback = await runPreview(true);
      if (!rollback.cancelled) {
        error.value = failure ?? `Couldn't switch ${kind}; kept the previous one.`;
      }
    }
  }

  function stopPreview() {
    previewToken++;
    releasePreview();
    // A new preview/call starts unmuted; keep capture gating in step.
    audioMuted.value = false;
    videoMuted.value = false;
    setCaptureAudioMuted(false);
    setCaptureVideoMuted(false);
  }

  function applyMuteState() {
    localStream.value?.getAudioTracks().forEach((t) => { t.enabled = !audioMuted.value; });
    localStream.value?.getVideoTracks().forEach((t) => { t.enabled = !videoMuted.value; });
    setCaptureAudioMuted(audioMuted.value);
    setCaptureVideoMuted(videoMuted.value);
  }

  // Tell connected call peers about a local mute / camera-off change so their
  // UI can reflect it (the local track toggle alone is invisible to them).
  async function broadcastControl(action: Record<string, unknown>) {
    try {
      const { peers } = useCall();
      if (!peers.value.length) return;
      for (const p of peers.value) {
        invoke("send_control", { peerId: p, action }).catch(() => {});
      }
    } catch (e) {
      console.warn("[media] broadcastControl failed:", e);
    }
  }

  function toggleAudio() {
    audioMuted.value = !audioMuted.value;
    applyMuteState();
    void broadcastControl({ action: "mute", muted: audioMuted.value });
  }

  function toggleVideo() {
    videoMuted.value = !videoMuted.value;
    applyMuteState();
    void broadcastControl({ action: "video_off", off: videoMuted.value });
  }

  function setVideoMuted(muted: boolean) {
    videoMuted.value = muted;
    applyMuteState();
    void broadcastControl({ action: "video_off", off: videoMuted.value });
  }

  async function switchCamera(deviceId: string) {
    await switchDevice("camera", deviceId);
  }

  async function switchMic(deviceId: string) {
    await switchDevice("mic", deviceId);
  }

  async function switchSpeaker(deviceId: string) {
    selectedSpeaker.value = deviceId;
    await useSettings().save({ preferredSpeaker: deviceId || null });
    applyPreferredSpeaker();
  }

  // Front/rear on phones (by facing mode, or the camera labelled with the
  // opposite facing); next camera in the list on desktop.
  async function flipCamera() {
    if (cameras.value.length < 2) await enumerateDevices();
    const track = localStream.value?.getVideoTracks()[0];
    const settings = track?.getSettings();
    const currentId = settings?.deviceId || selectedCamera.value;
    const currentFacing = settings?.facingMode === "environment" || settings?.facingMode === "user"
      ? settings.facingMode
      : null;

    if (isMobileDevice() || currentFacing) {
      // Unknown facing: phones open the front camera for calls by default.
      const facingNow = currentFacing ?? preferredFacing ?? "user";
      const target: "user" | "environment" = facingNow === "user" ? "environment" : "user";
      const pattern = target === "environment" ? /back|rear|environment/i : /front|user|face/i;
      const match = cameras.value.find((c) => c.deviceId !== currentId && pattern.test(c.label));
      if (match) {
        await switchDevice("camera", match.deviceId);
        preferredFacing = target;
        return;
      }
      // Labels unknown (no permission yet / generic names): ask by facing.
      const previousCamera = selectedCamera.value;
      const previousFacing = preferredFacing;
      selectedCamera.value = "";
      preferredFacing = target;
      if (!localStream.value) return;
      const hadVideo = localStream.value.getVideoTracks().length > 0;
      const { gotVideo, cancelled } = await runPreview(true);
      if (!cancelled && hadVideo && !gotVideo) {
        const failure = error.value;
        selectedCamera.value = previousCamera;
        preferredFacing = previousFacing;
        const rollback = await runPreview(true);
        if (!rollback.cancelled) {
          error.value = failure ?? "Couldn't flip the camera; kept the current one.";
        }
      }
      return;
    }

    if (cameras.value.length < 2) return;
    const index = cameras.value.findIndex((c) => c.deviceId === currentId);
    const next = cameras.value[(index + 1) % cameras.value.length]!;
    if (next.deviceId !== currentId) await switchDevice("camera", next.deviceId);
  }

  // ── Android native call mode / audio routing ─────────────────────

  function refreshAndroidAudioState() {
    const bridge = androidBridge();
    if (!bridge) return;
    try {
      const route = bridge.getAudioRoute();
      if (route === "speaker" || route === "earpiece" || route === "bluetooth") androidAudioRoute.value = route;
      hasBluetoothAudio.value = !!bridge.hasBluetoothAudio();
    } catch (e) {
      console.warn("[media] Android audio state unavailable:", e);
    }
  }

  /** Foreground service + communication audio mode. Call after
   *  getUserMedia succeeded (RECORD_AUDIO must already be granted). */
  function startAndroidCallMode(title: string, body: string, hasCamera: boolean) {
    const bridge = androidBridge();
    if (!bridge) return;
    try {
      bridge.startCallMode(title, body, hasCamera);
    } catch (e) {
      console.warn("[media] startCallMode failed:", e);
    }
    refreshAndroidAudioState();
  }

  function stopAndroidCallMode() {
    const bridge = androidBridge();
    if (!bridge) return;
    try {
      bridge.stopCallMode();
    } catch (e) {
      console.warn("[media] stopCallMode failed:", e);
    }
  }

  function setAndroidAudioRoute(route: AndroidAudioRoute): boolean {
    const bridge = androidBridge();
    if (!bridge) return false;
    let ok = false;
    try {
      ok = !!bridge.setAudioRoute(route);
    } catch (e) {
      console.warn("[media] setAudioRoute failed:", e);
    }
    if (ok) androidAudioRoute.value = route;
    refreshAndroidAudioState();
    return ok;
  }

  return {
    localStream, cameras, microphones, speakers, selectedCamera, selectedMic, selectedSpeaker,
    canPickSpeaker, facingMode,
    micLevel, audioMuted, videoMuted, error,
    enumerateDevices, startPreview, stopPreview,
    toggleAudio, toggleVideo, setVideoMuted, switchCamera, switchMic, switchSpeaker,
    isAndroidPlatform, androidAudioRoute, hasBluetoothAudio,
    flipCamera, startAndroidCallMode, stopAndroidCallMode,
    setAndroidAudioRoute, refreshAndroidAudioState,
  };
}

if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    stopMicLevelMonitor();
    if (deviceChangeHandler && typeof navigator !== "undefined" && navigator.mediaDevices?.removeEventListener) {
      navigator.mediaDevices.removeEventListener("devicechange", deviceChangeHandler);
    }
    deviceChangeListenerAttached = false;
    deviceChangeHandler = null;
  });
}
