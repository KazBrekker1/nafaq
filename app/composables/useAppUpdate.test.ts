import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauriMocks = vi.hoisted(() => ({
  check: vi.fn(),
  isTauri: vi.fn(() => true),
  platform: vi.fn(() => "macos"),
  relaunch: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
}));

vi.mock("@tauri-apps/plugin-os", () => ({
  platform: tauriMocks.platform,
}));

vi.mock("@tauri-apps/plugin-process", () => ({
  relaunch: tauriMocks.relaunch,
}));

vi.mock("@tauri-apps/plugin-updater", () => ({
  check: tauriMocks.check,
}));

function fakeUpdate(version: string, downloadAndInstall = vi.fn()) {
  return { version, body: null, downloadAndInstall, close: vi.fn(async () => {}) };
}

async function freshUpdater() {
  vi.resetModules();
  return await import("./useAppUpdate");
}

describe("useAppUpdate (desktop)", () => {
  beforeEach(() => {
    vi.useRealTimers();
    vi.clearAllMocks();
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.platform.mockReturnValue("macos");
  });

  it("reports unsupported on iOS and in the plain web build", async () => {
    tauriMocks.platform.mockReturnValue("ios");
    let { useAppUpdate } = await freshUpdater();
    let updater = useAppUpdate();
    await updater.checkForUpdate();
    expect(updater.updatePlatform.value).toBe("ios");
    expect(updater.status.value).toBe("unsupported");

    tauriMocks.isTauri.mockReturnValue(false);
    ({ useAppUpdate } = await freshUpdater());
    updater = useAppUpdate();
    await updater.checkForUpdate();
    expect(updater.updatePlatform.value).toBe("web");
    expect(updater.status.value).toBe("unsupported");
    expect(tauriMocks.check).not.toHaveBeenCalled();

    // PWA mode reports "web" even when Tauri internals are shimmed
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.platform.mockReturnValue("web" as never);
    (window as unknown as { __NAFAQ_PWA__?: boolean }).__NAFAQ_PWA__ = true;
    try {
      ({ useAppUpdate } = await freshUpdater());
      updater = useAppUpdate();
      await updater.checkForUpdate();
      expect(updater.updatePlatform.value).toBe("web");
      expect(updater.status.value).toBe("unsupported");
      expect(tauriMocks.check).not.toHaveBeenCalled();
    } finally {
      delete (window as unknown as { __NAFAQ_PWA__?: boolean }).__NAFAQ_PWA__;
    }
  });

  it("stores available update metadata", async () => {
    tauriMocks.check.mockResolvedValue({
      version: "0.9.0",
      body: "Bug fixes",
      downloadAndInstall: vi.fn(),
      close: vi.fn(async () => {}),
    });
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdate();

    expect(updater.updatePlatform.value).toBe("desktop");
    expect(updater.status.value).toBe("available");
    expect(updater.latestVersion.value).toBe("0.9.0");
    expect(updater.releaseNotes.value).toBe("Bug fixes");
    expect(updater.isUpdateAvailable.value).toBe(true);
    expect(updater.hasUpdate.value).toBe(true);
  });

  it("downloads, tracks progress, and relaunches", async () => {
    vi.useFakeTimers();
    const downloadAndInstall = vi.fn(async (onEvent) => {
      onEvent({ event: "Started", data: { contentLength: 100 } });
      onEvent({ event: "Progress", data: { chunkLength: 40 } });
      onEvent({ event: "Progress", data: { chunkLength: 60 } });
      onEvent({ event: "Finished" });
    });
    tauriMocks.check.mockResolvedValue(fakeUpdate("0.9.0", downloadAndInstall));
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdate();
    const install = updater.downloadAndInstall();
    await vi.runAllTimersAsync();
    await install;

    expect(downloadAndInstall).toHaveBeenCalledOnce();
    expect(updater.downloadProgress.value).toBe(100);
    expect(updater.progressKnown.value).toBe(true);
    expect(updater.downloadedBytes.value).toBe(100);
    expect(updater.totalBytes.value).toBe(100);
    expect(updater.status.value).toBe("installing");
    expect(tauriMocks.relaunch).toHaveBeenCalledOnce();
  });

  it("checks automatically only once per session", async () => {
    tauriMocks.check.mockResolvedValue(null);
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdateOnce();
    await useAppUpdate().checkForUpdateOnce();

    expect(tauriMocks.check).toHaveBeenCalledOnce();
    expect(updater.status.value).toBe("uptodate");
  });

  it("re-checks on returning to the app once the 6h interval is due", async () => {
    vi.useFakeTimers();
    tauriMocks.check.mockResolvedValue(null);
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    updater.startUpdateChecks();
    updater.startUpdateChecks();
    await vi.advanceTimersByTimeAsync(0);
    expect(tauriMocks.check).toHaveBeenCalledOnce();

    document.dispatchEvent(new Event("visibilitychange"));
    await vi.advanceTimersByTimeAsync(0);
    expect(tauriMocks.check).toHaveBeenCalledOnce();

    vi.setSystemTime(Date.now() + 6 * 60 * 60 * 1000);
    document.dispatchEvent(new Event("visibilitychange"));
    await vi.advanceTimersByTimeAsync(0);
    expect(tauriMocks.check).toHaveBeenCalledTimes(2);
  });

  it("surfaces check failures", async () => {
    tauriMocks.check.mockRejectedValue(new Error("manifest missing"));
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdate();

    expect(updater.status.value).toBe("error");
    expect(updater.errorKind.value).toBe("check");
    expect(updater.errorMessage.value).toBe("manifest missing");
    expect(updater.hasUpdate.value).toBe(false);
    error.mockRestore();
  });

  it("keeps automatic check failures silent", async () => {
    tauriMocks.check.mockRejectedValue(new Error("offline"));
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdateOnce();

    expect(updater.status.value).toBe("idle");
    expect(updater.errorMessage.value).toBeNull();
    warn.mockRestore();
  });

  it("surfaces the failure of an automatic check a manual check joined", async () => {
    let failCheck!: (error: Error) => void;
    tauriMocks.check.mockReturnValue(new Promise((_, reject) => { failCheck = reject; }));
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    const automatic = updater.checkForUpdateOnce();
    const manual = updater.checkForUpdate();
    failCheck(new Error("rate limited"));
    await Promise.all([automatic, manual]);

    expect(tauriMocks.check).toHaveBeenCalledOnce();
    expect(updater.status.value).toBe("error");
    expect(updater.errorMessage.value).toBe("GitHub is limiting update checks right now. Try again in an hour.");
    warn.mockRestore();
    error.mockRestore();
  });

  it("remembers the dismissed version", async () => {
    tauriMocks.check.mockResolvedValue(fakeUpdate("0.9.0"));
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdate();
    updater.dismissUpdate();

    expect(updater.dismissedVersion.value).toBe("0.9.0");
  });

  it("releases the previous update resource when a new check replaces it", async () => {
    const first = fakeUpdate("0.9.0");
    const second = fakeUpdate("0.9.1");
    tauriMocks.check.mockResolvedValueOnce(first).mockResolvedValueOnce(second);
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdate();
    await updater.checkForUpdate();

    expect(first.close).toHaveBeenCalledOnce();
    expect(second.close).not.toHaveBeenCalled();
    expect(updater.latestVersion.value).toBe("0.9.1");
  });

  it("waits for an in-flight check before installing", async () => {
    vi.useFakeTimers();
    let resolveCheck!: (update: unknown) => void;
    const update = fakeUpdate("0.9.0");
    tauriMocks.check.mockReturnValue(new Promise((resolve) => { resolveCheck = resolve; }));
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    const checking = updater.checkForUpdateOnce();
    const install = updater.downloadAndInstall();
    resolveCheck(update);
    await checking;
    await vi.runAllTimersAsync();
    await install;

    expect(tauriMocks.check).toHaveBeenCalledOnce();
    expect(update.downloadAndInstall).toHaveBeenCalledOnce();
    expect(tauriMocks.relaunch).toHaveBeenCalledOnce();
  });

  it("ignores a second install click while one is running", async () => {
    vi.useFakeTimers();
    const update = fakeUpdate("0.9.0");
    tauriMocks.check.mockResolvedValue(update);
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdate();
    const first = updater.downloadAndInstall();
    const second = updater.downloadAndInstall();
    await vi.runAllTimersAsync();
    await Promise.all([first, second]);

    expect(update.downloadAndInstall).toHaveBeenCalledOnce();
    expect(tauriMocks.relaunch).toHaveBeenCalledOnce();
  });

  it("surfaces a signature failure without relaunching and keeps the update for a retry", async () => {
    vi.useFakeTimers();
    const downloadAndInstall = vi.fn()
      .mockRejectedValueOnce(new Error("signature rejected"))
      .mockResolvedValueOnce(undefined);
    const update = fakeUpdate("0.9.0", downloadAndInstall);
    tauriMocks.check.mockResolvedValue(update);
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdate();
    await updater.downloadAndInstall();

    expect(updater.status.value).toBe("error");
    expect(updater.errorKind.value).toBe("download");
    expect(updater.errorMessage.value).toBe("The download didn't pass its signature check, so it wasn't installed.");
    expect(updater.latestVersion.value).toBe("0.9.0");
    expect(updater.hasUpdate.value).toBe(true);
    expect(tauriMocks.relaunch).not.toHaveBeenCalled();

    const retry = updater.downloadAndInstall();
    await vi.runAllTimersAsync();
    await retry;

    expect(tauriMocks.check).toHaveBeenCalledOnce();
    expect(downloadAndInstall).toHaveBeenCalledTimes(2);
    expect(tauriMocks.relaunch).toHaveBeenCalledOnce();
    error.mockRestore();
  });
});

type ApkCallbacks = {
  onProgress: (id: string, downloaded: number, total: number) => void;
  onReady: (id: string) => void;
  onError: (id: string, message: string) => void;
};
type TestWindow = Window & {
  __NAFAQ_ANDROID__?: { installApk: (url: string, callbackId: string) => void };
  __NAFAQ_ANDROID_APK__?: ApkCallbacks;
};

const APK_URL = "https://github.com/KazBrekker1/nafaq/releases/download/main-v0.12.1/nafaq-v0.12.1-release.apk";

function release(tag: string, assets: Array<{ name: string; browser_download_url: string }>, body = "## What's New\n- Faster calls\n\n## Installation\nDownload the APK") {
  return { ok: true, status: 200, json: async () => ({ tag_name: tag, body, assets }) };
}

describe("useAppUpdate (android)", () => {
  const win = window as TestWindow;
  const fetchMock = vi.fn();
  const installApk = vi.fn();

  beforeEach(() => {
    vi.useRealTimers();
    vi.clearAllMocks();
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.platform.mockReturnValue("android");
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("useRuntimeConfig", () => ({ public: { appVersion: "0.12.0" } }));
    win.__NAFAQ_ANDROID__ = { installApk };
    delete win.__NAFAQ_ANDROID_APK__;
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    delete win.__NAFAQ_ANDROID__;
    delete win.__NAFAQ_ANDROID_APK__;
  });

  it("detects main-v0.12.1 as newer than 0.12.0 and picks the signed APK", async () => {
    fetchMock.mockResolvedValue(release("main-v0.12.1", [
      { name: "nafaq-v0.12.1-release-unsigned.apk", browser_download_url: "https://example.invalid/unsigned.apk" },
      { name: "latest.json", browser_download_url: "https://example.invalid/latest.json" },
      { name: "nafaq-v0.12.1-release.apk", browser_download_url: APK_URL },
    ]));
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdate();

    expect(fetchMock).toHaveBeenCalledWith(
      "https://api.github.com/repos/KazBrekker1/nafaq/releases/latest",
      expect.anything(),
    );
    expect(tauriMocks.check).not.toHaveBeenCalled();
    expect(updater.updatePlatform.value).toBe("android");
    expect(updater.status.value).toBe("available");
    expect(updater.latestVersion.value).toBe("0.12.1");
    expect(updater.releaseNotes.value).toBe("• Faster calls");

    void updater.downloadAndInstall();
    await vi.waitFor(() => expect(installApk).toHaveBeenCalledOnce());
    expect(installApk.mock.calls[0]![0]).toBe(APK_URL);
  });

  it("reports up to date for the same version or a release without an APK", async () => {
    fetchMock.mockResolvedValueOnce(release("main-v0.12.0", [{ name: "nafaq.apk", browser_download_url: APK_URL }]));
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdate();
    expect(updater.status.value).toBe("uptodate");

    fetchMock.mockResolvedValueOnce(release("nafaq-v0.13.0", [{ name: "latest.json", browser_download_url: "x" }]));
    await updater.checkForUpdate();
    expect(updater.status.value).toBe("uptodate");
    expect(updater.latestVersion.value).toBeNull();
  });

  it("explains a GitHub rate limit", async () => {
    fetchMock.mockResolvedValue({ ok: false, status: 403, json: async () => ({}) });
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();

    await updater.checkForUpdate();

    expect(updater.status.value).toBe("error");
    expect(updater.errorKind.value).toBe("check");
    expect(updater.errorMessage.value).toBe("GitHub is limiting update checks right now. Try again in an hour.");
    error.mockRestore();
  });

  it("streams APK download progress and lands on ready", async () => {
    fetchMock.mockResolvedValue(release("main-v0.12.1", [{ name: "nafaq-v0.12.1-release.apk", browser_download_url: APK_URL }]));
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();
    await updater.checkForUpdate();

    const install = updater.downloadAndInstall();
    await vi.waitFor(() => expect(installApk).toHaveBeenCalledOnce());
    const callbackId = installApk.mock.calls[0]![1] as string;
    const callbacks = win.__NAFAQ_ANDROID_APK__!;

    expect(updater.status.value).toBe("downloading");
    callbacks.onProgress(callbackId, 0, -1);
    expect(updater.progressKnown.value).toBe(false);
    callbacks.onProgress(callbackId, 25 * 1024 * 1024, 50 * 1024 * 1024);
    expect(updater.downloadProgress.value).toBe(50);
    expect(updater.downloadedBytes.value).toBe(25 * 1024 * 1024);
    expect(updater.totalBytes.value).toBe(50 * 1024 * 1024);
    // A stale callback from another request is ignored.
    callbacks.onProgress("someone-else", 1, 2);
    expect(updater.downloadProgress.value).toBe(50);

    callbacks.onProgress(callbackId, 50 * 1024 * 1024, 50 * 1024 * 1024);
    callbacks.onReady(callbackId);
    await install;

    expect(updater.status.value).toBe("ready");
    expect(updater.downloadProgress.value).toBe(100);
    expect(updater.hasUpdate.value).toBe(true);
    expect(updater.isBusy.value).toBe(false);

    // Tapping Install again from "ready" reopens the installer (native reuses the cached APK).
    const again = updater.downloadAndInstall();
    await vi.waitFor(() => expect(installApk).toHaveBeenCalledTimes(2));
    expect(installApk.mock.calls[1]![0]).toBe(APK_URL);
    win.__NAFAQ_ANDROID_APK__!.onReady(installApk.mock.calls[1]![1] as string);
    await again;
    expect(updater.status.value).toBe("ready");
  });

  it("turns an [install-permission] rejection into a permission error and retries the same APK", async () => {
    fetchMock.mockResolvedValue(release("main-v0.12.1", [{ name: "nafaq-v0.12.1-release.apk", browser_download_url: APK_URL }]));
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();
    await updater.checkForUpdate();

    const install = updater.downloadAndInstall();
    await vi.waitFor(() => expect(installApk).toHaveBeenCalledOnce());
    win.__NAFAQ_ANDROID_APK__!.onError(
      installApk.mock.calls[0]![1] as string,
      "[install-permission] Allow Nafaq to install apps, then tap Install again.",
    );
    await install;

    expect(updater.status.value).toBe("error");
    expect(updater.errorKind.value).toBe("permission");
    expect(updater.errorMessage.value).toBe("Allow Nafaq to install apps, then tap Install again.");
    expect(updater.latestVersion.value).toBe("0.12.1");
    expect(updater.hasUpdate.value).toBe(true);

    const retry = updater.downloadAndInstall();
    await vi.waitFor(() => expect(installApk).toHaveBeenCalledTimes(2));
    expect(fetchMock).toHaveBeenCalledOnce();
    expect(installApk.mock.calls[1]![0]).toBe(APK_URL);
    win.__NAFAQ_ANDROID_APK__!.onReady(installApk.mock.calls[1]![1] as string);
    await retry;
    expect(updater.status.value).toBe("ready");
    error.mockRestore();
  });

  it("keeps the update after an interrupted download", async () => {
    fetchMock.mockResolvedValue(release("main-v0.12.1", [{ name: "nafaq-v0.12.1-release.apk", browser_download_url: APK_URL }]));
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    const { useAppUpdate } = await freshUpdater();
    const updater = useAppUpdate();
    await updater.checkForUpdate();

    const install = updater.downloadAndInstall();
    await vi.waitFor(() => expect(installApk).toHaveBeenCalledOnce());
    win.__NAFAQ_ANDROID_APK__!.onError(
      installApk.mock.calls[0]![1] as string,
      "Download failed: connection dropped (100 of 200 bytes)",
    );
    await install;

    expect(updater.errorKind.value).toBe("download");
    expect(updater.errorMessage.value).toBe("The download was interrupted. Check your connection and try again.");
    expect(updater.latestVersion.value).toBe("0.12.1");
    error.mockRestore();
  });
});

describe("formatReleaseNotes", () => {
  it("keeps only what changed as plain lines", async () => {
    const { formatReleaseNotes } = await freshUpdater();
    expect(formatReleaseNotes("## What's New\n- One [link](https://x)\n* Two\n\n## Installation\nsteps")).toBe("• One link\n• Two");
    expect(formatReleaseNotes("")).toBeNull();
  });
});

describe("version helpers", () => {
  it("normalizes tag prefixes and compares semver", async () => {
    const { normalizeVersion, isNewerVersion } = await freshUpdater();
    expect(normalizeVersion("main-v0.12.1")).toBe("0.12.1");
    expect(normalizeVersion("nafaq-v0.7.1")).toBe("0.7.1");
    expect(normalizeVersion("v1.0.0")).toBe("1.0.0");
    expect(isNewerVersion("main-v0.12.1", "0.12.0")).toBe(true);
    expect(isNewerVersion("main-v0.12.0", "0.12.0")).toBe(false);
    expect(isNewerVersion("v0.9.10", "0.10.0")).toBe(false);
    expect(isNewerVersion("1.0.0", "0.99.99")).toBe(true);
  });
});
