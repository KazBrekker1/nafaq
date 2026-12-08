import { useSettings } from "~/composables/useSettings";
import {
  applySendLevel,
  capProfileForPreference,
  fitCaptureDimensions,
  highLayerProfile,
  LOW_LAYER_PROFILE,
  type VideoProfile,
} from "~/utils/sendQuality";
import { isMobile } from "./shared";

/** High simulcast layer at its best (phones capped to 960×540 @ 15 fps). */
export const DEFAULT_PROFILE: VideoProfile = highLayerProfile(isMobile);
/** Low simulcast layer: fixed, never follows the call size or congestion. */
export const LOW_PROFILE: VideoProfile = LOW_LAYER_PROFILE;

// Call-size profile (quality-profile-changed), capped by the user's video
// quality / data saver settings, and the backend controller's congestion
// level (send-quality-changed); capture follows their combination.
// Read-only outside this module.
let callSizeProfile: VideoProfile = { ...DEFAULT_PROFILE };
export let baseProfile: VideoProfile = { ...DEFAULT_PROFILE };
let sendLevel = 0;
// Counts quality-profile-changed events so the start-up profile fetch can't
// overwrite a newer event that raced it.
export let qualityProfileEvents = 0;

export interface QualityProfilePayload {
  peer_count: number;
  bitrate_bps: number;
  fps: number;
  max_width: number;
  max_height: number;
}

export function noteQualityProfileEvent() {
  qualityProfileEvents++;
}

export function setBaseProfileFromBackend({ bitrate_bps, fps, max_width, max_height }: QualityProfilePayload) {
  callSizeProfile = {
    bitrateBps: bitrate_bps,
    fps: Math.min(fps, DEFAULT_PROFILE.fps),
    maxWidth: Math.min(max_width, DEFAULT_PROFILE.maxWidth),
    maxHeight: Math.min(max_height, DEFAULT_PROFILE.maxHeight),
  };
  refreshBaseProfile();
}

export function refreshBaseProfile() {
  const { videoQuality, dataSaver } = useSettings().settings.value;
  baseProfile = capProfileForPreference(callSizeProfile, videoQuality, dataSaver);
}

export function setSendLevel(level: number) {
  sendLevel = level;
}

export function resetProfiles() {
  callSizeProfile = { ...DEFAULT_PROFILE };
  baseProfile = { ...DEFAULT_PROFILE };
  sendLevel = 0;
}

export function effectiveProfile() {
  return applySendLevel(baseProfile, sendLevel);
}

/** Capture size for the stream's video track (track settings), see
 *  fitCaptureDimensions. Prefer the live <video> size once known: track
 *  settings can lag a device rotation. */
export function resolveCaptureDimensions(
  stream?: MediaStream | null,
  bounds: Pick<VideoProfile, "maxWidth" | "maxHeight"> = effectiveProfile(),
) {
  const settings = stream?.getVideoTracks()[0]?.getSettings();
  return fitCaptureDimensions(Number(settings?.width || 0), Number(settings?.height || 0), bounds);
}
