// Outbound video profile as decided by the Rust send-quality controller
// (src-tauri/src/quality.rs). The backend owns the decision and emits a level;
// this mirrors `apply_level` so capture resolution/fps follow the encoder.

export interface VideoProfile {
  bitrateBps: number;
  fps: number;
  maxWidth: number;
  maxHeight: number;
}

export type SendQuality = "good" | "degraded" | "poor";

// Simulcast layers, mirroring src-tauri: High is the 0–2 peer call-size
// profile (connection.rs quality_profile_for_peers, capped on phones), Low the
// fixed thumbnail (quality.rs LOW_LAYER_PROFILE).
export function highLayerProfile(mobile: boolean): VideoProfile {
  return mobile
    ? { bitrateBps: 850_000, fps: 15, maxWidth: 960, maxHeight: 540 }
    : { bitrateBps: 850_000, fps: 24, maxWidth: 1280, maxHeight: 720 };
}

export const LOW_LAYER_PROFILE: VideoProfile = { bitrateBps: 120_000, fps: 10, maxWidth: 320, maxHeight: 180 };

export const MAX_SEND_LEVEL = 3;

export function applySendLevel(base: VideoProfile, level: number): VideoProfile {
  const clamped = Math.max(0, Math.min(MAX_SEND_LEVEL, Math.round(level)));
  const [bitratePct, fpsCap, small] = ([
    [100, Infinity, false],
    [60, 8, false],
    [35, 6, true],
    [20, 5, true],
  ] as const)[clamped]!;
  return {
    bitrateBps: Math.min(base.bitrateBps, Math.max(80_000, Math.floor(base.bitrateBps / 100) * bitratePct)),
    fps: Math.min(base.fps, fpsCap),
    maxWidth: small ? Math.min(base.maxWidth, 320) : base.maxWidth,
    maxHeight: small ? Math.min(base.maxHeight, 180) : base.maxHeight,
  };
}

export function sendQualityForLevel(level: number): SendQuality {
  if (level <= 0) return "good";
  if (level === 1) return "degraded";
  return "poor";
}

export type VideoQualityPreference = "auto" | "low" | "medium" | "high";

// User ceiling from Settings → video quality / data saver. "auto" and "high"
// leave the call-size profile alone; the backend's congestion levels still
// apply on top of whatever this returns.
const PREFERENCE_CAPS: Partial<Record<VideoQualityPreference, VideoProfile>> = {
  low: { bitrateBps: 150_000, fps: 8, maxWidth: 320, maxHeight: 180 },
  medium: { bitrateBps: 250_000, fps: 10, maxWidth: 480, maxHeight: 270 },
};

export function capProfileForPreference(
  profile: VideoProfile,
  videoQuality: VideoQualityPreference,
  dataSaver: boolean,
): VideoProfile {
  const cap = PREFERENCE_CAPS[dataSaver ? "low" : videoQuality];
  if (!cap) return profile;
  return {
    bitrateBps: Math.min(profile.bitrateBps, cap.bitrateBps),
    fps: Math.min(profile.fps, cap.fps),
    maxWidth: Math.min(profile.maxWidth, cap.maxWidth),
    maxHeight: Math.min(profile.maxHeight, cap.maxHeight),
  };
}

export interface CaptureDimensions {
  width: number;
  height: number;
}

function evenDimension(value: number, fallback: number) {
  const normalized = Number.isFinite(value) ? Math.max(2, Math.round(value)) : fallback;
  return normalized % 2 === 0 ? normalized : normalized - 1;
}

// Capture size for a source of `sourceWidth`×`sourceHeight` within the
// profile's pixel box, orientation-aware: a portrait source (e.g. an Android
// phone held upright) gets the box rotated, so it keeps the same resolution
// instead of being squeezed into a landscape frame with black side bars.
// Never upscales; both dimensions are even (encoder requirement).
export function fitCaptureDimensions(
  sourceWidth: number,
  sourceHeight: number,
  bounds: Pick<VideoProfile, "maxWidth" | "maxHeight">,
): CaptureDimensions {
  const longEdge = Math.max(bounds.maxWidth, bounds.maxHeight);
  const shortEdge = Math.min(bounds.maxWidth, bounds.maxHeight);
  if (!(sourceWidth > 0 && sourceHeight > 0)) {
    return {
      width: evenDimension(bounds.maxWidth, bounds.maxWidth),
      height: evenDimension(bounds.maxHeight, bounds.maxHeight),
    };
  }
  const portrait = sourceHeight > sourceWidth;
  const boxWidth = portrait ? shortEdge : longEdge;
  const boxHeight = portrait ? longEdge : shortEdge;
  const scale = Math.min(boxWidth / sourceWidth, boxHeight / sourceHeight, 1);
  return {
    width: evenDimension(sourceWidth * scale, boxWidth),
    height: evenDimension(sourceHeight * scale, boxHeight),
  };
}
