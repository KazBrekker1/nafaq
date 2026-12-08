import { beforeEach, describe, expect, it, vi } from "vitest";
import { ref } from "vue";

const settings = vi.hoisted(() => ({ value: null as unknown as { value: Record<string, unknown> } }));
vi.mock("~/composables/useSettings", () => ({ useSettings: () => ({ settings: settings.value }) }));

const { DEFAULT_PROFILE, LOW_PROFILE, effectiveProfile, resetProfiles, setBaseProfileFromBackend, setSendLevel } =
  await import("./profile");

describe("capture profiles", () => {
  beforeEach(() => {
    settings.value = ref({ videoQuality: "auto", dataSaver: false });
    resetProfiles();
  });

  it("starts at the desktop High layer, with a fixed Low layer", () => {
    expect(DEFAULT_PROFILE).toEqual({ bitrateBps: 850_000, fps: 24, maxWidth: 1280, maxHeight: 720 });
    expect(LOW_PROFILE).toEqual({ bitrateBps: 120_000, fps: 10, maxWidth: 320, maxHeight: 180 });
    expect(effectiveProfile()).toEqual(DEFAULT_PROFILE);
  });

  it("follows the backend's call-size profile, never above the device's High layer", () => {
    setBaseProfileFromBackend({ peer_count: 3, bitrate_bps: 700_000, fps: 20, max_width: 960, max_height: 540 });
    expect(effectiveProfile()).toEqual({ bitrateBps: 700_000, fps: 20, maxWidth: 960, maxHeight: 540 });
    setBaseProfileFromBackend({ peer_count: 1, bitrate_bps: 900_000, fps: 30, max_width: 1920, max_height: 1080 });
    expect(effectiveProfile()).toEqual({ bitrateBps: 900_000, fps: 24, maxWidth: 1280, maxHeight: 720 });
  });

  it("applies the user cap and the congestion level on top", () => {
    settings.value.value = { videoQuality: "medium", dataSaver: false };
    setBaseProfileFromBackend({ peer_count: 1, bitrate_bps: 850_000, fps: 24, max_width: 1280, max_height: 720 });
    expect(effectiveProfile()).toEqual({ bitrateBps: 250_000, fps: 10, maxWidth: 480, maxHeight: 270 });
    setSendLevel(2);
    expect(effectiveProfile()).toEqual({ bitrateBps: 87_500, fps: 6, maxWidth: 320, maxHeight: 180 });
  });
});
