import { isDesktopOs, type Os } from "./platform";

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
  consumePendingNotificationTap?: () => string | null;
  ensureCallServiceRunning?: () => boolean;
  installApk?: (url: string, callbackId: string) => void;
  requestNotificationPermission?: () => void;
}

export interface NafaqAndroidNav {
  onNotificationTap: (peerId: string, kind: "dm" | "call") => void;
}

export interface PendingNotificationTap {
  peerId: string;
  kind: "dm" | "call";
}

export function parsePendingNotificationTap(raw: string | null | undefined): PendingNotificationTap | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as Partial<PendingNotificationTap>;
    if (typeof parsed.peerId === "string" && parsed.peerId && (parsed.kind === "dm" || parsed.kind === "call")) {
      return { peerId: parsed.peerId, kind: parsed.kind };
    }
  } catch {
    // ignore malformed bridge payload
  }
  return null;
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
