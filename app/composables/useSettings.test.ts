import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));

async function freshSettings() {
  vi.resetModules();
  const { useSettings, ensureLoaded } = await import("./useSettings");
  const api = useSettings();
  await ensureLoaded();
  return api;
}

describe("useSettings background keys", () => {
  beforeEach(() => {
    mocks.invoke.mockReset();
    vi.spyOn(console, "warn").mockImplementation(() => {});
  });

  it("starts with safe defaults until the backend answers", async () => {
    mocks.invoke.mockRejectedValue(new Error("no backend"));
    const { settings } = await freshSettings();
    expect(settings.value).toMatchObject({ runInBackground: false, launchAtLogin: false, notificationsEnabled: true });
  });

  it("applies the backend's values and ignores backend-owned keys", async () => {
    mocks.invoke.mockImplementation(async (cmd: string) => cmd === "get_settings"
      ? { runInBackground: true, launchAtLogin: true, notificationsEnabled: false, identityStatus: "ok" }
      : undefined);
    const { settings } = await freshSettings();
    expect(settings.value).toMatchObject({ runInBackground: true, launchAtLogin: true, notificationsEnabled: false });
    expect(settings.value).not.toHaveProperty("identityStatus");
  });

  it("saves a patch and reverts it when the backend rejects", async () => {
    mocks.invoke.mockImplementation(async (cmd: string) => cmd === "get_settings" ? { launchAtLogin: false } : undefined);
    const { settings, save } = await freshSettings();

    expect(await save({ launchAtLogin: true, runInBackground: true })).toBe(true);
    expect(mocks.invoke).toHaveBeenCalledWith("update_settings", { settings: { launchAtLogin: true, runInBackground: true } });
    expect(settings.value.launchAtLogin).toBe(true);

    mocks.invoke.mockRejectedValueOnce(new Error("disk full"));
    expect(await save({ notificationsEnabled: false })).toBe(false);
    expect(settings.value.notificationsEnabled).toBe(true);
  });
});
