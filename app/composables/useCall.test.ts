import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ref } from "vue";

type Handler = (event: { payload: unknown }) => void;

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(async () => undefined),
  handlers: new Map<string, Handler>(),
  settings: { value: { notificationsEnabled: true } },
  blocked: new Set<string>(),
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: Handler) => {
    mocks.handlers.set(name, handler);
    return () => mocks.handlers.delete(name);
  }),
}));
vi.mock("./useSettings", () => ({ useSettings: () => ({ settings: mocks.settings }) }));
vi.mock("./useContacts", () => ({
  useContacts: () => ({
    isBlocked: (id: string) => mocks.blocked.has(id),
    displayName: (id: string) => (id === "layla" ? "Layla" : id),
  }),
}));
vi.mock("./useNodeRuntime", () => ({
  useNodeRuntime: () => ({ nodeId: ref("me"), ticket: ref(null), relayStatus: ref("online"), init: async () => {} }),
  onIdentityChanged: () => () => {},
}));

const bridge = { notifyIncomingCall: vi.fn(), cancelIncomingCallNotification: vi.fn() };
const win = window as unknown as { __NAFAQ_ANDROID__?: typeof bridge };
let hidden = true;

async function freshCall() {
  vi.resetModules();
  mocks.handlers.clear();
  const { useCall } = await import("./useCall");
  const call = useCall();
  await vi.waitFor(() => expect(mocks.handlers.has("call-cancel-received")).toBe(true));
  return call;
}

function invite(peerId = "layla") {
  mocks.handlers.get("call-invite-received")!({ payload: { peer_id: peerId, ticket: "t" } });
}

describe("useCall Android incoming-call notification", () => {
  beforeEach(() => {
    bridge.notifyIncomingCall.mockReset();
    bridge.cancelIncomingCallNotification.mockReset();
    mocks.settings.value.notificationsEnabled = true;
    mocks.blocked.clear();
    hidden = true;
    win.__NAFAQ_ANDROID__ = bridge;
    vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
    vi.stubGlobal("useMedia", () => ({ stopPreview: () => {} }));
    vi.stubGlobal("navigateTo", () => {});
  });

  afterEach(() => {
    delete win.__NAFAQ_ANDROID__;
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("rings while hidden and cancels once ringing ends", async () => {
    const call = await freshCall();
    invite();
    expect(bridge.notifyIncomingCall).toHaveBeenCalledWith("Layla", "layla");

    await call.declineInvite();
    expect(bridge.cancelIncomingCallNotification).toHaveBeenCalledOnce();
  });

  it("cancels when the caller hangs up first", async () => {
    await freshCall();
    invite();
    mocks.handlers.get("call-cancel-received")!({ payload: { peer_id: "layla" } });
    expect(bridge.cancelIncomingCallNotification).toHaveBeenCalledOnce();
  });

  it("stays quiet when visible, disabled or blocked, and never throws off Android", async () => {
    const call = await freshCall();
    hidden = false;
    invite();
    await call.declineInvite();
    hidden = true;
    mocks.settings.value.notificationsEnabled = false;
    invite();
    await call.declineInvite();
    mocks.settings.value.notificationsEnabled = true;
    mocks.blocked.add("layla");
    invite();
    expect(call.state.value).toBe("idle");
    expect(call.incomingInvite.value).toBeNull();
    mocks.blocked.delete("layla");
    delete win.__NAFAQ_ANDROID__;
    expect(() => invite()).not.toThrow();
    await expect(call.declineInvite()).resolves.toBeUndefined();

    expect(bridge.notifyIncomingCall).not.toHaveBeenCalled();
  });
});
