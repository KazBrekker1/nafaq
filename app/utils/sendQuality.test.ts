import { describe, expect, it } from "vitest";
import {
  applySendLevel,
  capProfileForPreference,
  fitCaptureDimensions,
  highLayerProfile,
  LOW_LAYER_PROFILE,
  sendQualityForLevel,
} from "./sendQuality";

const base = { bitrateBps: 400_000, fps: 12, maxWidth: 640, maxHeight: 360 };

describe("applySendLevel", () => {
  // Must stay in step with apply_level in src-tauri/src/quality.rs.
  it("matches the backend level table", () => {
    expect(applySendLevel(base, 0)).toEqual(base);
    expect(applySendLevel(base, 1)).toEqual({ bitrateBps: 240_000, fps: 8, maxWidth: 640, maxHeight: 360 });
    expect(applySendLevel(base, 2)).toEqual({ bitrateBps: 140_000, fps: 6, maxWidth: 320, maxHeight: 180 });
    expect(applySendLevel(base, 3)).toEqual({ bitrateBps: 80_000, fps: 5, maxWidth: 320, maxHeight: 180 });
  });

  it("never exceeds the base profile", () => {
    const small = { bitrateBps: 150_000, fps: 8, maxWidth: 320, maxHeight: 180 };
    expect(applySendLevel(small, 1).fps).toBe(8);
    expect(applySendLevel(small, 3).bitrateBps).toBe(80_000);
    expect(applySendLevel({ ...small, bitrateBps: 60_000 }, 3).bitrateBps).toBe(60_000);
  });

  it("maps levels to the UI quality indicator", () => {
    expect([0, 1, 2, 3].map(sendQualityForLevel)).toEqual(["good", "degraded", "poor", "poor"]);
  });
});

describe("capProfileForPreference", () => {
  it("leaves the profile alone for auto and high", () => {
    expect(capProfileForPreference(base, "auto", false)).toEqual(base);
    expect(capProfileForPreference(base, "high", false)).toEqual(base);
  });

  it("caps low and medium", () => {
    expect(capProfileForPreference(base, "low", false)).toEqual({ bitrateBps: 150_000, fps: 8, maxWidth: 320, maxHeight: 180 });
    expect(capProfileForPreference(base, "medium", false)).toEqual({ bitrateBps: 250_000, fps: 10, maxWidth: 480, maxHeight: 270 });
  });

  it("never raises a profile that is already below the cap", () => {
    const crowded = { bitrateBps: 150_000, fps: 8, maxWidth: 320, maxHeight: 180 };
    expect(capProfileForPreference(crowded, "medium", false)).toEqual(crowded);
  });

  it("data saver means at most low", () => {
    const low = capProfileForPreference(base, "low", false);
    expect(capProfileForPreference(base, "high", true)).toEqual(low);
    expect(capProfileForPreference(base, "auto", true)).toEqual(low);
    expect(capProfileForPreference(base, "medium", true)).toEqual(low);
  });
});

describe("fitCaptureDimensions", () => {
  const bounds = { maxWidth: 640, maxHeight: 360 };

  it("fits a landscape source into the box", () => {
    expect(fitCaptureDimensions(1280, 720, bounds)).toEqual({ width: 640, height: 360 });
    expect(fitCaptureDimensions(640, 480, bounds)).toEqual({ width: 480, height: 360 });
  });

  it("rotates the box for a portrait source instead of letterboxing it", () => {
    expect(fitCaptureDimensions(720, 1280, bounds)).toEqual({ width: 360, height: 640 });
    expect(fitCaptureDimensions(480, 640, bounds)).toEqual({ width: 360, height: 480 });
  });

  it("never upscales and keeps both dimensions even", () => {
    expect(fitCaptureDimensions(320, 240, bounds)).toEqual({ width: 320, height: 240 });
    const odd = fitCaptureDimensions(1001, 563, bounds);
    expect(odd.width % 2).toBe(0);
    expect(odd.height % 2).toBe(0);
    expect(odd.width).toBeLessThanOrEqual(640);
    expect(odd.height).toBeLessThanOrEqual(360);
  });

  it("uses the box itself when the source size is unknown", () => {
    expect(fitCaptureDimensions(0, 0, bounds)).toEqual({ width: 640, height: 360 });
  });
});

describe("simulcast layer profiles", () => {
  // Must stay in step with quality_profile_for_peers (connection.rs) and
  // LOW_LAYER_PROFILE (quality.rs).
  it("High is the 0–2 peer profile, capped on phones", () => {
    expect(highLayerProfile(false)).toEqual({ bitrateBps: 850_000, fps: 24, maxWidth: 1280, maxHeight: 720 });
    expect(highLayerProfile(true)).toEqual({ bitrateBps: 850_000, fps: 15, maxWidth: 960, maxHeight: 540 });
  });

  it("Low is a fixed 320×180 thumbnail", () => {
    expect(LOW_LAYER_PROFILE).toEqual({ bitrateBps: 120_000, fps: 10, maxWidth: 320, maxHeight: 180 });
    expect(fitCaptureDimensions(1280, 720, LOW_LAYER_PROFILE)).toEqual({ width: 320, height: 180 });
    expect(fitCaptureDimensions(720, 1280, LOW_LAYER_PROFILE)).toEqual({ width: 180, height: 320 });
  });
});
