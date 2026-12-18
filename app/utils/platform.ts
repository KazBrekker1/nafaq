import * as tauriCore from "@tauri-apps/api/core";
import { platform } from "@tauri-apps/plugin-os";

export type Os = ReturnType<typeof platform>;

/** True when running inside the browser/PWA shim installed by pwa-bridge.client.ts. */
export function isPwaMode(): boolean {
  if (typeof window === "undefined") return false;
  return Boolean((window as unknown as { __NAFAQ_PWA__?: boolean }).__NAFAQ_PWA__);
}

/** True when running inside a native Tauri runtime (not SSR, not PWA shim). */
export function isTauriRuntime(): boolean {
  if (typeof window === "undefined" || isPwaMode()) return false;
  try {
    if (typeof tauriCore.isTauri === "function") return tauriCore.isTauri();
  } catch {
    // fall through
  }
  return Boolean((globalThis as { isTauri?: boolean }).isTauri);
}

/** The OS reported by `@tauri-apps/plugin-os`, or null outside Tauri / during SSR. */
export function currentOs(): Os | null {
  if (typeof window === "undefined") return null;
  try {
    return platform();
  } catch {
    return null;
  }
}

export function isDesktopOs(os: Os | null): boolean {
  return os === "macos" || os === "windows" || os === "linux";
}

/** True on native desktop Tauri (macOS, Windows, Linux), never in SSR or PWA mode. */
export function isDesktopRuntime(): boolean {
  return isTauriRuntime() && isDesktopOs(currentOs());
}

/** True on Android (native Tauri Android or Android browser/PWA). SSR-safe. */
export function isAndroidDevice(): boolean {
  const os = currentOs();
  if (os === "android") return true;
  if (os !== null && (os as string) !== "web") return false;
  return typeof navigator !== "undefined" && /android/i.test(navigator.userAgent);
}

/** True on Android/iOS (native mobile Tauri or mobile browser/PWA). SSR-safe. */
export function isMobileDevice(): boolean {
  const os = currentOs();
  if (os === "android" || os === "ios") return true;
  if (os !== null && (os as string) !== "web") return false;
  return typeof navigator !== "undefined" && /android|iphone|ipad|ipod/i.test(navigator.userAgent);
}
