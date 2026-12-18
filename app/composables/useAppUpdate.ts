import { relaunch } from "@tauri-apps/plugin-process";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { computed, readonly, ref } from "vue";
import { androidBridge } from "~/utils/androidBridge";
import { currentOs, isDesktopOs, isPwaMode, isTauriRuntime } from "~/utils/platform";

const REPO = "KazBrekker1/nafaq";
const LATEST_RELEASE_API = `https://api.github.com/repos/${REPO}/releases/latest`;
// Re-check this often while the app stays open (desktop windows can stay up for days).
const RECHECK_MS = 6 * 60 * 60 * 1000;
// NafaqAndroidBridge.kt prefixes the "install unknown apps" rejection with this.
const ERR_INSTALL_PERMISSION = "[install-permission]";
const PROMPTED_KEY = "nafaq:update-prompted";

export type UpdateStatus =
  | "idle"
  | "checking"
  | "available"
  | "downloading"
  /** Desktop: installing, then relaunching into the new version. */
  | "installing"
  /** Android: the APK is downloaded and the system install dialog is open. */
  | "ready"
  | "uptodate"
  /** iOS (App Store) and the plain web build: nothing to install in-app. */
  | "unsupported"
  | "error";

/** What failed, so the UI can offer the right next step. */
export type UpdateErrorKind = "check" | "download" | "permission";

export type UpdatePlatform = "desktop" | "android" | "ios" | "web";

/** Callbacks NafaqAndroidBridge.installApk reports back through. */
interface AndroidApkCallbacks {
  onProgress: (callbackId: string, downloaded: number, total: number) => void;
  onReady: (callbackId: string) => void;
  onError: (callbackId: string, message: string) => void;
}

type UpdateWindow = Window & {
  __NAFAQ_ANDROID_APK__?: AndroidApkCallbacks;
};

/**
 * Cross-platform in-app updater.
 *
 * Desktop (macOS/Windows/Linux): Tauri's `updater` plugin checks the signed `latest.json`
 * on GitHub Releases, downloads + verifies the signature, installs, and we relaunch.
 *
 * Android: the updater plugin doesn't support mobile. Instead a newer release is found via
 * the GitHub API, and `window.__NAFAQ_ANDROID__.installApk` downloads the APK (progress via
 * `window.__NAFAQ_ANDROID_APK__`) and opens the system install dialog.
 *
 * Module-level singleton state so the home footer, the update modal and Settings share one
 * source of truth.
 */
const status = ref<UpdateStatus>("idle");
const latestVersion = ref<string | null>(null);
const releaseNotes = ref<string | null>(null);
const downloadedBytes = ref(0);
// null while the size is unknown (no Content-Length) → the UI shows an indeterminate bar.
const totalBytes = ref<number | null>(null);
const errorMessage = ref<string | null>(null);
const errorKind = ref<UpdateErrorKind | null>(null);
// The version the user closed the modal on, so an automatic check doesn't pop the same
// update at them again this session.
const dismissedVersion = ref<string | null>(null);
const lastCheckedAt = ref<number | null>(null);

/** What to install, by platform: desktop holds the resolved Update handle, Android the APK's URL. */
type Pending = { update?: Update; apkUrl?: string };
let pending: Pending = {};

let inFlightCheck: Promise<void> | null = null;
let inFlightInstall: Promise<void> | null = null;
let sessionCheck: Promise<void> | null = null;
// Whether the running check may swallow its error. A manual check that joins an in-flight
// automatic one flips this, so its failure still surfaces.
let currentCheckSilent = true;

// Swap the pending handle, releasing a replaced desktop Update resource on the Rust side.
function setPending(next: Pending) {
  const previous = pending.update;
  pending = next;
  if (previous && previous !== next.update) {
    previous.close().catch((error) => console.warn("[update] failed to release update resource:", error));
  }
}

// ── State transitions ──────────────────────────────────────────────────────
// Every status change goes through one of these, so what belongs to a status is set and what
// doesn't is cleared in the same step: no error text outliving its error, no install handle
// or version left over from an update that is gone.
function clearError() {
  errorMessage.value = null;
  errorKind.value = null;
}
function resetProgress() {
  downloadedBytes.value = 0;
  totalBytes.value = null;
}
function clearUpdate() {
  latestVersion.value = null;
  releaseNotes.value = null;
  setPending({});
  resetProgress();
}
function setChecking() {
  clearError();
  status.value = "checking";
}
function setUpToDate() {
  clearUpdate();
  clearError();
  status.value = "uptodate";
}
function setUnsupported() {
  clearUpdate();
  clearError();
  status.value = "unsupported";
}
function setAvailable(version: string, notes: string | null, handle: Pending) {
  clearError();
  resetProgress();
  latestVersion.value = version;
  releaseNotes.value = notes;
  setPending(handle);
  status.value = "available";
}
function setDownloading() {
  clearError();
  resetProgress();
  status.value = "downloading";
}
function setProgress(downloaded: number, total: number | null) {
  downloadedBytes.value = downloaded;
  totalBytes.value = total;
}
function setInstalling() {
  clearError();
  status.value = "installing";
}
function setReady() {
  clearError();
  status.value = "ready";
}
/** A failed step. A failed check leaves nothing to install; a failed download keeps the update for a retry. */
function setError(kind: UpdateErrorKind, message: string) {
  if (kind === "check") clearUpdate();
  errorKind.value = kind;
  errorMessage.value = message;
  status.value = "error";
}

/**
 * Release notes as plain text for the update dialog: keep only what changed (drop any
 * "Installation" section) and turn the markdown into plain lines.
 */
export function formatReleaseNotes(body: string | null | undefined): string | null {
  if (!body) return null;
  const text = body
    .split(/^##\s+Installation\b/im)[0]!
    .replace(/^##\s+What's New\s*$/im, "")
    .replace(/^#{1,6}\s+/gm, "")
    .replace(/^[-*]\s+/gm, "• ")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
  return text || null;
}

function detectPlatform(): UpdatePlatform {
  if (typeof window === "undefined" || isPwaMode() || !isTauriRuntime()) return "web";
  const os = currentOs();
  if (os === "android") return "android";
  if (os === "ios") return "ios";
  if (isDesktopOs(os)) return "desktop";
  return "web";
}

// The OS never changes at runtime, so this is resolved once on first use.
const updatePlatform = computed<UpdatePlatform>(() => detectPlatform());

const isUpdateAvailable = computed(() => status.value === "available");
/** An update exists and hasn't been installed yet (includes a failed install, for retry). */
const hasUpdate = computed(
  () =>
    latestVersion.value !== null &&
    (["available", "downloading", "installing", "ready"].includes(status.value) ||
      (status.value === "error" && errorKind.value !== "check")),
);
const isBusy = computed(() => ["checking", "downloading", "installing"].includes(status.value));
const downloadProgress = computed(() =>
  totalBytes.value ? Math.min(100, Math.round((downloadedBytes.value / totalBytes.value) * 100)) : 0,
);
const progressKnown = computed(() => totalBytes.value !== null);

/** Strip a leading "main-v" / "nafaq-v" / "v", so "main-v0.12.1" → "0.12.1". */
export function normalizeVersion(v: string): string {
  return v.trim().replace(/^(main-v|nafaq-v|v)/i, "").trim();
}

/** True when `candidate` is a strictly newer semver (major.minor.patch) than `current`. */
export function isNewerVersion(candidate: string, current: string): boolean {
  const parse = (v: string) => normalizeVersion(v).split(/[.+-]/).slice(0, 3).map((n) => parseInt(n, 10) || 0);
  const a = parse(candidate);
  const b = parse(current);
  for (let i = 0; i < 3; i++) {
    const ai = a[i] ?? 0;
    const bi = b[i] ?? 0;
    if (ai > bi) return true;
    if (ai < bi) return false;
  }
  return false;
}

function currentAppVersion(): string {
  try {
    // Nuxt auto-import; absent (ReferenceError) or mocked in plain unit tests.
    const version = useRuntimeConfig().public.appVersion;
    if (typeof version === "string" && version) return version;
  } catch {
    // fall through
  }
  return "0.0.0";
}

/** Turn plugin/network errors into a sentence a person can act on. */
function describeError(e: unknown, kind: UpdateErrorKind): { kind: UpdateErrorKind; message: string } {
  const raw = e instanceof Error ? e.message : String(e);
  if (raw.includes(ERR_INSTALL_PERMISSION)) {
    return {
      kind: "permission",
      message:
        raw.slice(raw.indexOf(ERR_INSTALL_PERMISSION) + ERR_INSTALL_PERMISSION.length).trim() ||
        "Allow Nafaq to install apps, then tap Install again.",
    };
  }
  if (/failed to fetch|networkerror|load failed|error sending request|unable to resolve host|timed? ?out|abort|dns|connect/i.test(raw)) {
    return {
      kind,
      message: kind === "check"
        ? "Couldn't reach GitHub to check for updates. Check your connection and try again."
        : "The download was interrupted. Check your connection and try again.",
    };
  }
  if (/GitHub API 403|rate limit/i.test(raw)) {
    return { kind, message: "GitHub is limiting update checks right now. Try again in an hour." };
  }
  if (/signature/i.test(raw)) {
    return { kind, message: "The download didn't pass its signature check, so it wasn't installed." };
  }
  // Drop Rust/plugin wrapper prefixes ("Plugin invoke error: …").
  const message = raw.replace(/^(plugin invoke error|invoke rejected|error):\s*/gi, "").trim();
  return { kind, message: message || "Something went wrong. Try again." };
}

function fail(e: unknown, kind: UpdateErrorKind) {
  const d = describeError(e, kind);
  setError(d.kind, d.message);
  console.error(`[update] ${kind} failed`, e);
}

interface GitHubRelease {
  tag_name: string;
  body?: string | null;
  assets?: Array<{ name: string; browser_download_url: string }>;
}

async function checkAndroid(): Promise<void> {
  const res = await fetch(LATEST_RELEASE_API, {
    headers: { Accept: "application/vnd.github+json" },
    signal: AbortSignal.timeout?.(15_000),
  });
  if (!res.ok) throw new Error(`GitHub API ${res.status}`);
  const data = (await res.json()) as GitHubRelease;

  const tag = data.tag_name;
  if (!tag || !isNewerVersion(tag, currentAppVersion())) return setUpToDate();

  // Prefer a signed release APK; fall back to any .apk.
  const assets = data.assets ?? [];
  const apk =
    assets.find((a) => /\.apk$/i.test(a.name) && !/unsigned/i.test(a.name)) ??
    assets.find((a) => /\.apk$/i.test(a.name));
  // Release published but the APK isn't attached yet (CI still uploading) — not an error.
  if (!apk) return setUpToDate();

  setAvailable(normalizeVersion(tag), formatReleaseNotes(data.body), { apkUrl: apk.browser_download_url });
}

async function checkDesktop(): Promise<void> {
  const update = await check({ timeout: 15_000 });
  if (!update) return setUpToDate();
  setAvailable(normalizeVersion(update.version), formatReleaseNotes(update.body), { update });
}

async function runCheck(): Promise<void> {
  const target = updatePlatform.value;
  if (target === "web" || target === "ios") return setUnsupported();

  const before = { status: status.value, kind: errorKind.value, message: errorMessage.value };
  setChecking();
  try {
    if (target === "android") await checkAndroid();
    else await checkDesktop();
    lastCheckedAt.value = Date.now();
  } catch (error) {
    if (currentCheckSilent) {
      // A failed background check (usually just offline) puts back what was showing.
      status.value = before.status === "checking" ? "idle" : before.status;
      errorKind.value = before.kind;
      errorMessage.value = before.message;
      console.warn("[update] automatic update check failed:", error);
      return;
    }
    fail(error, "check");
  }
}

function startCheck(silent: boolean): Promise<void> {
  if (inFlightCheck) {
    if (!silent) currentCheckSilent = false;
    return inFlightCheck;
  }
  // Don't re-check over an update the user is already acting on.
  if (isBusy.value || status.value === "ready" || (silent && hasUpdate.value)) return Promise.resolve();
  currentCheckSilent = silent;
  inFlightCheck = runCheck().finally(() => {
    inFlightCheck = null;
  });
  return inFlightCheck;
}

/** Manual check: failures surface as an error. Never throws. */
function checkForUpdate(): Promise<void> {
  return startCheck(false);
}

// Automatic check: runs at most once per app session, however many times the caller
// (e.g. the home page) remounts. Manual retries use checkForUpdate.
function checkForUpdateOnce(): Promise<void> {
  sessionCheck ??= startCheck(true);
  return sessionCheck;
}

/**
 * Check on launch, then again every few hours and whenever the app comes back to the
 * foreground after that long (Android resumes, the desktop window reopens). Idempotent.
 */
let scheduled = false;
let recheckTimer: ReturnType<typeof setInterval> | null = null;
let visibilityHandler: (() => void) | null = null;
function startUpdateChecks(): void {
  if (scheduled || typeof window === "undefined") return;
  scheduled = true;
  void checkForUpdateOnce();
  const due = () => !lastCheckedAt.value || Date.now() - lastCheckedAt.value >= RECHECK_MS;
  recheckTimer = setInterval(() => {
    if (due()) void startCheck(true);
  }, 30 * 60 * 1000);
  visibilityHandler = () => {
    if (document.visibilityState === "visible" && due()) void startCheck(true);
  };
  document.addEventListener("visibilitychange", visibilityHandler);
}

/**
 * True the first time it's asked about a given version, so the update modal opens by
 * itself once per release; afterwards the home footer is the reminder.
 */
function shouldPromptFor(version: string): boolean {
  try {
    if (localStorage.getItem(PROMPTED_KEY) === version) return false;
    localStorage.setItem(PROMPTED_KEY, version);
  } catch {
    // storage unavailable — prompting again is harmless
  }
  return true;
}

function dismissUpdate() {
  dismissedVersion.value = latestVersion.value;
}

// ── Android APK hand-off ────────────────────────────────────────────────────
const apkRequests = new Map<string, { resolve: () => void; reject: (error: Error) => void }>();
let apkRequestSeq = 0;

function ensureApkCallbacks(win: UpdateWindow) {
  win.__NAFAQ_ANDROID_APK__ = {
    onProgress(callbackId, downloaded, total) {
      if (apkRequests.has(callbackId)) setProgress(downloaded, total > 0 ? total : null);
    },
    onReady(callbackId) {
      apkRequests.get(callbackId)?.resolve();
      apkRequests.delete(callbackId);
    },
    onError(callbackId, message) {
      apkRequests.get(callbackId)?.reject(new Error(message));
      apkRequests.delete(callbackId);
    },
  };
}

/** Resolves once the system installer is on screen; progress lands in downloadedBytes/totalBytes. */
function installApk(url: string): Promise<void> {
  const win = window as UpdateWindow;
  const install = androidBridge()?.installApk;
  if (typeof install !== "function") {
    return Promise.reject(new Error("This version of the app can't install updates. Download the latest APK from GitHub."));
  }
  ensureApkCallbacks(win);
  const callbackId = `apk-${Date.now()}-${++apkRequestSeq}`;
  return new Promise<void>((resolve, reject) => {
    apkRequests.set(callbackId, { resolve, reject });
    try {
      install.call(androidBridge(), url, callbackId);
    } catch (error) {
      apkRequests.delete(callbackId);
      reject(error instanceof Error ? error : new Error(String(error)));
    }
  });
}

async function installAndroid(apkUrl: string): Promise<void> {
  try {
    setDownloading();
    await installApk(apkUrl);
    // The system dialog is up. If the user backs out, "ready" keeps an Install button that
    // reopens it from the already-downloaded file.
    setReady();
  } catch (error) {
    fail(error, "download");
  }
}

async function installDesktop(update: Update): Promise<void> {
  try {
    setDownloading();
    await update.downloadAndInstall((event) => {
      switch (event.event) {
        case "Started":
          setProgress(0, event.data.contentLength || null);
          break;
        case "Progress":
          setProgress(downloadedBytes.value + event.data.chunkLength, totalBytes.value);
          break;
        case "Finished":
          if (totalBytes.value) setProgress(totalBytes.value, totalBytes.value);
          setInstalling();
          break;
      }
    });
  } catch (error) {
    fail(error, "download");
    return;
  }

  // Installed. A very fast download can reach here in well under a frame, so hold the
  // "installing / restarting" state briefly so the user sees it happen.
  setInstalling();
  await new Promise((resolve) => setTimeout(resolve, 700));
  try {
    await relaunch();
  } catch (error) {
    // The new version is installed; only the automatic restart failed.
    setError("download", "The update is installed. Quit and reopen Nafaq to finish.");
    console.error("[update] relaunch failed", error);
  }
}

async function runInstall(): Promise<void> {
  const target = updatePlatform.value;
  if (target === "web" || target === "ios") return setUnsupported();
  // Wait for a check that's already running (e.g. the automatic one) rather than bailing
  // out, then fall back to a fresh check if nothing is pending.
  if (inFlightCheck) await inFlightCheck;
  if (!pending.update && !pending.apkUrl) await checkForUpdate();

  if (target === "android") {
    if (pending.apkUrl) await installAndroid(pending.apkUrl);
    return;
  }
  if (pending.update) await installDesktop(pending.update);
}

/**
 * Download + install the pending update. De-duplicated: a second tap while one runs joins it.
 *
 * Desktop: downloads, verifies the signature, installs, then relaunches.
 * Android: downloads the APK with progress, then opens the system install dialog.
 */
function downloadAndInstall(): Promise<void> {
  inFlightInstall ??= runInstall().finally(() => {
    inFlightInstall = null;
  });
  return inFlightInstall;
}

export function useAppUpdate() {
  return {
    status: readonly(status),
    latestVersion: readonly(latestVersion),
    releaseNotes: readonly(releaseNotes),
    downloadProgress,
    progressKnown,
    downloadedBytes: readonly(downloadedBytes),
    totalBytes: readonly(totalBytes),
    errorMessage: readonly(errorMessage),
    errorKind: readonly(errorKind),
    updatePlatform,
    dismissedVersion: readonly(dismissedVersion),
    isUpdateAvailable,
    hasUpdate,
    isBusy,
    checkForUpdate,
    checkForUpdateOnce,
    startUpdateChecks,
    shouldPromptFor,
    dismissUpdate,
    downloadAndInstall,
    formatReleaseNotes,
  };
}

if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    if (recheckTimer !== null) {
      clearInterval(recheckTimer);
      recheckTimer = null;
    }
    if (visibilityHandler) {
      document.removeEventListener("visibilitychange", visibilityHandler);
      visibilityHandler = null;
    }
    scheduled = false;
  });
}
