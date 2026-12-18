import { describe, expect, it, vi } from "vitest";
import { parsePendingNotificationTap, shouldStayForeground } from "./androidBridge";
import type { Os } from "./platform";

vi.mock("@tauri-apps/plugin-os", () => ({ platform: () => "macos" }));

function stay(os: Os | null, { hidden = true, runInBackground = false, androidServiceRunning = false } = {}) {
  return shouldStayForeground({ hidden, os, runInBackground, androidServiceRunning });
}

describe("shouldStayForeground", () => {
  it("is always foreground while visible", () => {
    for (const os of ["macos", "android", "ios", null] as const) {
      expect(stay(os, { hidden: false })).toBe(true);
    }
  });

  it("keeps hidden desktop windows foreground only with the tray on", () => {
    for (const os of ["macos", "windows", "linux"] as const) {
      expect(stay(os, { runInBackground: true })).toBe(true);
      expect(stay(os, { runInBackground: false })).toBe(false);
    }
  });

  it("follows the foreground service on Android, not the setting", () => {
    expect(stay("android", { androidServiceRunning: true })).toBe(true);
    expect(stay("android", { runInBackground: true, androidServiceRunning: false })).toBe(false);
  });

  it("always backgrounds on iOS and unknown platforms", () => {
    expect(stay("ios", { runInBackground: true, androidServiceRunning: true })).toBe(false);
    expect(stay(null, { runInBackground: true })).toBe(false);
  });
});

describe("parsePendingNotificationTap", () => {
  it("parses valid payloads and rejects invalid ones", () => {
    expect(parsePendingNotificationTap('{"peerId":"abc","kind":"dm"}')).toEqual({ peerId: "abc", kind: "dm" });
    expect(parsePendingNotificationTap('{"peerId":"abc","kind":"call"}')).toEqual({ peerId: "abc", kind: "call" });
    expect(parsePendingNotificationTap('{"peerId":"abc","kind":"other"}')).toBeNull();
    expect(parsePendingNotificationTap("not-json")).toBeNull();
    expect(parsePendingNotificationTap(null)).toBeNull();
  });
});
