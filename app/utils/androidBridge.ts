import { platform } from "@tauri-apps/plugin-os";

export type Os = ReturnType<typeof platform>;
export type AndroidAudioRoute = "speaker" | "earpiece" | "bluetooth";

/** Native bridge injected by MainActivity into the Android WebView (NafaqAndroidBridge.kt). */
export interface NafaqAndroidBridge {
  startCallMode: (title: string, body: string, hasCamera: boolean) => void;
  stopCallMode: () => void;
  setAudioRoute: (route: AndroidAudioRoute) => boolean;
  getAudioRoute: () => AndroidAudioRoute;
  hasBluetoothAudio: () => boolean;
  startBackgroundService: () => boolean;
  stopBackgroundService: () => boolean;
  isBackgroundServiceRunning: () => boolean;
  isIgnoringBatteryOptimizations: () => boolean;
  requestIgnoreBatteryOptimizations: () => boolean;
  notifyIncomingCall: (callerName: string, peerId: string) => void;
  cancelIncomingCallNotification: () => void;
  notifyMessage: (senderName: string, preview: string, peerId: string) => void;
  cancelMessageNotification: (peerId: string) => void;
  clearMessageNotifications: () => void;
}

/** The bridge on Android; null everywhere else. */
export function androidBridge(): NafaqAndroidBridge | null {
  if (typeof window === "undefined") return null;
  return (window as unknown as { __NAFAQ_ANDROID__?: NafaqAndroidBridge }).__NAFAQ_ANDROID__ ?? null;
}

/**
 * The bridge when an incoming call or message should raise an Android alert:
 * notifications on and the app hidden. Desktop alerts come from the Rust
 * backend (notifications.rs), so this is null there.
 */
export function androidAlertBridge(notificationsEnabled: boolean): NafaqAndroidBridge | null {
  return notificationsEnabled && document.hidden ? androidBridge() : null;
}

/** The OS, or null outside Tauri. */
export function currentOs(): Os | null {
  try {
    return platform();
  } catch {
    return null;
  }
}

export function isDesktopOs(os: Os | null): boolean {
  return os === "macos" || os === "windows" || os === "linux";
}

/**
 * Whether the backend should keep presence gossip running. Hidden only means
 * backgrounded when nothing keeps the node alive: the tray on desktop, the
 * foreground service on Android. iOS suspends idle apps, so it always pauses.
 */
export function shouldStayForeground({ hidden, os, runInBackground, androidServiceRunning }: {
  hidden: boolean;
  os: Os | null;
  runInBackground: boolean;
  androidServiceRunning: boolean;
}): boolean {
  if (!hidden) return true;
  if (isDesktopOs(os)) return runInBackground;
  if (os === "android") return androidServiceRunning;
  return false;
}
