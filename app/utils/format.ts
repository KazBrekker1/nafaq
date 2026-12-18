import type { RelayStatus } from "~/composables/useNodeRuntime";

export function formatTime(ts: number): string {
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

// Compact list timestamp: "now", "5m", "14:32" (under a day), else "Mar 4".
// Pass `now` from useNow({ scheduler: (cb) => useIntervalFn(cb, 60_000) }) so
// rendered values advance (VueUse 15 removed `interval`; the default is rAF).
export function formatRelativeTime(ts: number, now: number): string {
  const diffMins = Math.floor((now - ts) / 60_000);
  if (diffMins < 1) return "now";
  if (diffMins < 60) return `${diffMins}m`;
  if (diffMins < 24 * 60) return formatTime(ts);
  return new Date(ts).toLocaleDateString([], { month: "short", day: "numeric" });
}

export type RelayStatusColor = "success" | "error" | "neutral";

export function relayStatusColor(status: RelayStatus): RelayStatusColor {
  switch (status) {
    case "online":
      return "success";
    case "degraded":
    case "offline":
      return "error";
    default:
      return "neutral";
  }
}

export function truncateNodeId(id: string, head = 4, tail = 4): string {
  if (id.length <= head + tail + 3) return id;
  return `${id.slice(0, head)}...${id.slice(-tail)}`;
}

export function shortNodeId(id: string): string {
  return truncateNodeId(id).replace("...", "…").toUpperCase();
}

export type ConnectionTransport = "direct" | "relay" | "none";

export interface PeerConnectionPath {
  peerId: string;
  transport: ConnectionTransport;
  rttMs: number | null;
  scope: "call" | "dm" | null;
}

export function blobToBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(reader.error ?? new Error("Could not read file"));
    reader.onload = () => {
      const url = String(reader.result ?? "");
      resolve(url.slice(url.indexOf(",") + 1));
    };
    reader.readAsDataURL(blob);
  });
}

export function formatMessagePreview(
  msg: { kind?: string; content?: string; fileName?: string | null },
  maxLen = 100,
): string {
  if (msg.kind === "voice") return "[Voice note]";
  if (msg.kind === "file") return `[File] ${msg.fileName || "file"}`;
  const text = (msg.content ?? "").trim().replace(/\s+/g, " ");
  if (maxLen > 0 && text.length > maxLen) return `${text.slice(0, maxLen).trimEnd()}…`;
  return text;
}

export function formatSize(bytes: number): string {
  if (bytes === 0) return "—";
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/** Download progress in MB, e.g. "12.3 MB" (also for 0 bytes, unlike formatSize). */
export function formatMegabytes(bytes: number): string {
  return `${(Math.max(0, bytes) / (1024 * 1024)).toFixed(1)} MB`;
}

export function avatarLetter(name: string): string {
  return (name || "?").charAt(0).toUpperCase();
}

/** "https://relay.example.com/" → "relay.example.com". */
export function relayHost(url: string | null | undefined): string {
  return (url ?? "").replace(/^https?:\/\//, "").replace(/\/+$/, "");
}

/** Calendar-day divider label: "Today", "Yesterday", or e.g. "Mar 4" / "Mar 4, 2025". */
export function formatDateDivider(ts: number, now = Date.now()): string {
  const d = new Date(ts);
  const today = new Date(now);
  today.setHours(0, 0, 0, 0);
  const target = new Date(d.getFullYear(), d.getMonth(), d.getDate());
  const diffDays = Math.round((today.getTime() - target.getTime()) / 86_400_000);
  if (diffDays === 0) return "Today";
  if (diffDays === 1) return "Yesterday";
  if (d.getFullYear() === today.getFullYear()) {
    return d.toLocaleDateString([], { month: "short", day: "numeric" });
  }
  return d.toLocaleDateString([], { month: "short", day: "numeric", year: "numeric" });
}

/** Calendar day key (YYYY-MM-DD in local time) for grouping messages by day. */
export function dateDayKey(ts: number): string {
  const d = new Date(ts);
  return `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`;
}

/** Human call duration: "45s", "4m 12s", "1h 2m". */
export function formatCallDuration(secs: number): string {
  const s = Math.max(0, Math.floor(secs));
  if (s < 60) return `${s}s`;
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const rem = s % 60;
  if (h > 0) return m > 0 ? `${h}h ${m}m` : `${h}h`;
  return rem > 0 ? `${m}m ${rem}s` : `${m}m`;
}

/** Compact mm:ss duration for voice notes. */
export function formatVoiceDuration(ms: number): string {
  const totalSecs = Math.max(0, Math.round(ms / 1000));
  const m = Math.floor(totalSecs / 60);
  const s = totalSecs % 60;
  return `${m}:${String(s).padStart(2, "0")}`;
}
