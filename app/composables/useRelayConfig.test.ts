import { beforeEach, describe, expect, it, vi } from "vitest";
import type { RelayConfigSnapshot } from "./useRelayConfig";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

function snapshot(overrides: Partial<RelayConfigSnapshot> = {}): RelayConfigSnapshot {
  return {
    activeId: "default",
    activeUrl: "https://iroh-relay.sanad.ink",
    isCustom: false,
    presets: [
      { id: "default", name: "Nafaq relay", url: "https://iroh-relay.sanad.ink", hasToken: false, isDefault: true },
      { id: "fam", name: "Family", url: "https://relay.example.com", hasToken: true, isDefault: false },
    ],
    inCall: false,
    onlineContacts: [],
    offlineContactCount: 0,
    ...overrides,
  };
}

async function fresh() {
  vi.resetModules();
  const { useRelayConfig } = await import("./useRelayConfig");
  return useRelayConfig();
}

describe("useRelayConfig", () => {
  beforeEach(() => invoke.mockReset());

  it("refuses to switch relays during a call", async () => {
    invoke.mockImplementation(async (cmd: string) => (cmd === "get_relay_config" ? snapshot({ inCall: true }) : undefined));
    const relay = await fresh();

    await expect(relay.switchRelay("fam")).rejects.toThrow(/during a call/);
    expect(invoke).not.toHaveBeenCalledWith("switch_relay", expect.anything());
    expect(relay.config.value?.inCall).toBe(true);
  });

  it("switches and stores the new snapshot when idle", async () => {
    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "get_relay_config") return snapshot();
      if (cmd === "switch_relay") return snapshot({ activeId: "fam", activeUrl: "https://relay.example.com", isCustom: true });
    });
    const relay = await fresh();

    await relay.switchRelay("fam");

    expect(invoke).toHaveBeenCalledWith("switch_relay", { id: "fam" });
    expect(relay.config.value).toMatchObject({ activeId: "fam", isCustom: true });
  });

  it("sends a blank token as null", async () => {
    invoke.mockResolvedValue(snapshot());
    const relay = await fresh();

    await relay.probe(" https://relay.example.com ", "");
    await relay.savePreset(" Family ", "https://relay.example.com", "", undefined);

    expect(invoke).toHaveBeenCalledWith("probe_relay", { url: "https://relay.example.com", authToken: null });
    expect(invoke).toHaveBeenCalledWith("save_relay_preset", {
      name: "Family", url: "https://relay.example.com", authToken: null, id: null,
    });
  });
});
