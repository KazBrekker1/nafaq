import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { StoredDmMessage } from "./useDM";

type Handler = (event: { payload: unknown }) => void;

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  handlers: new Map<string, Handler>(),
  identityHandlers: [] as Array<() => unknown>,
  platform: vi.fn(() => "macos"),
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
vi.mock("@tauri-apps/plugin-os", () => ({ platform: mocks.platform }));
vi.mock("./useSettings", () => ({ useSettings: () => ({ settings: mocks.settings }) }));
vi.mock("./useContacts", () => ({
  useContacts: () => ({
    isBlocked: (id: string) => mocks.blocked.has(id),
    displayName: (id: string) => (id === "layla" ? "Layla" : `${id.slice(0, 8)}…`),
  }),
}));
vi.mock("./useNodeRuntime", () => ({
  onIdentityChanged: (handler: () => unknown) => {
    mocks.identityHandlers.push(handler);
    return () => {};
  },
}));

function row(overrides: Partial<StoredDmMessage> = {}): StoredDmMessage {
  return {
    id: "m1",
    peerId: "peer",
    direction: "out",
    kind: "text",
    content: "hi",
    status: "sending",
    timestamp: 1,
    isRead: true,
    isRequest: false,
    ...overrides,
  };
}

// Default backend: empty store, every command succeeds.
function backend(overrides: Record<string, (args: any) => unknown> = {}) {
  mocks.invoke.mockImplementation(async (cmd: string, args: any) => {
    if (cmd in overrides) return overrides[cmd]!(args);
    if (cmd === "get_conversations" || cmd === "get_dm_messages") return [];
    return undefined;
  });
}

async function freshDM() {
  vi.resetModules();
  mocks.handlers.clear();
  mocks.identityHandlers.length = 0;
  const { useDM } = await import("./useDM");
  const dm = useDM();
  await vi.waitFor(() => expect(mocks.handlers.has("dm-file-transfer-failed")).toBe(true));
  await vi.waitFor(() => expect(mocks.invoke).toHaveBeenCalledWith("get_conversations"));
  return dm;
}

function emit(name: string, payload: unknown) {
  mocks.handlers.get(name)!({ payload });
}

describe("useDM", () => {
  beforeEach(() => {
    mocks.invoke.mockReset();
    mocks.platform.mockReturnValue("macos");
    vi.spyOn(console, "warn").mockImplementation(() => {});
  });

  it("hydrates the conversation list from SQLite", async () => {
    backend({
      get_conversations: () => [
        { peerId: "a", lastMessage: row({ peerId: "a", id: "x", timestamp: 5, direction: "in" }), unreadCount: 2, isRequest: false },
        { peerId: "b", lastMessage: row({ peerId: "b", id: "y", timestamp: 9, direction: "in" }), unreadCount: 1, isRequest: true },
      ],
    });
    const dm = await freshDM();
    await vi.waitFor(() => expect(dm.conversationList.value).toHaveLength(2));

    expect(dm.conversationList.value.map(c => c.peerId)).toEqual(["b", "a"]);
    expect(dm.totalUnread.value).toBe(3);
    expect(dm.requestPeers.value).toEqual({ b: true });
  });

  it("loads history on open and merges live rows by id", async () => {
    backend({
      get_dm_messages: () => [row({ id: "old", timestamp: 1 }), row({ id: "live", timestamp: 2, status: "sent" })],
    });
    const dm = await freshDM();
    emit("dm-received", {
      peer_id: "peer", isRequest: false,
      message: { type: "text", content: "hi" },
      stored: row({ id: "live", timestamp: 2, direction: "in", status: "delivered" }),
    });

    await dm.openConversation("peer");

    expect(dm.conversations.value.peer!.map(m => m.id)).toEqual(["old", "live"]);
    expect(mocks.invoke).toHaveBeenCalledWith("get_dm_messages", { peerId: "peer", limit: 200 });
    expect(mocks.invoke).toHaveBeenCalledWith("connect_dm", { nodeId: "peer" });
  });

  it("sends texts through send_dm_text and tracks status events", async () => {
    backend({ send_dm_text: ({ content }) => row({ id: "uuid-1", content, status: "sending" }) });
    const dm = await freshDM();

    const msg = await dm.sendText("peer", "hello");
    expect(mocks.invoke).toHaveBeenCalledWith("send_dm_text", { peerId: "peer", content: "hello" });
    expect(msg.id).toBe("uuid-1");

    emit("dm-status-changed", { peer_id: "peer", id: "uuid-1", status: "queued", reason: "offline" });
    expect(msg.status).toBe("queued");
    expect(msg.failReason).toBe("offline");

    emit("dm-status-changed", { peer_id: "peer", id: "uuid-1", status: "sent" });
    expect(msg.status).toBe("sent");
    expect(msg.failReason).toBeNull();
  });

  it("does not downgrade an early delivery ack", async () => {
    backend({ send_dm_text: () => row({ id: "u" }) });
    const dm = await freshDM();
    const msg = await dm.sendText("peer", "hi");

    emit("dm-ack-received", { peer_id: "peer", id: "u" });
    emit("dm-status-changed", { peer_id: "peer", id: "u", status: "sent" });

    expect(msg.status).toBe("delivered");
  });

  it("retries a failed message via retry_dm_message", async () => {
    backend({
      send_dm_text: () => row({ id: "u" }),
      retry_dm_message: ({ id }) => row({ id, status: "failed" }),
    });
    const dm = await freshDM();
    const msg = await dm.sendText("peer", "hi");
    emit("dm-status-changed", { peer_id: "peer", id: "u", status: "failed", reason: "boom" });

    await dm.retryMessage("u");

    expect(mocks.invoke).toHaveBeenCalledWith("retry_dm_message", { id: "u" });
    expect(msg.status).toBe("sending");
  });

  it("counts unread messages outside the open conversation and flags requests", async () => {
    backend();
    const dm = await freshDM();

    emit("dm-received", { peer_id: "a", isRequest: false, message: { type: "text" }, stored: row({ id: "1", peerId: "a", direction: "in" }) });
    emit("dm-received", { peer_id: "b", isRequest: true, message: { type: "text" }, stored: row({ id: "2", peerId: "b", direction: "in", isRequest: true }) });
    // Redelivery of the same row doesn't count twice.
    emit("dm-received", { peer_id: "a", isRequest: false, message: { type: "text" }, stored: row({ id: "1", peerId: "a", direction: "in" }) });
    expect(dm.totalUnread.value).toBe(2);
    expect(dm.requestPeers.value.b).toBe(true);

    dm.markRead("a");
    expect(dm.totalUnread.value).toBe(1);
    expect(mocks.invoke).toHaveBeenCalledWith("mark_dm_read", { peerId: "a" });
  });

  it("walks an incoming file offer through accept, progress and save", async () => {
    backend({
      accept_file_offer: ({ fileId }) => row({ id: fileId, kind: "file", direction: "in", status: "receiving", fileName: "a.txt", fileSize: 10 }),
    });
    const dm = await freshDM();
    const offer = row({ id: "f1", kind: "file", direction: "in", status: "offered", fileName: "a.txt", fileSize: 10 });
    emit("dm-file-offered", { peer_id: "peer", file_id: "f1", message: offer });
    const msg = dm.conversations.value.peer![0]!;
    expect(msg.status).toBe("offered");

    await dm.acceptFileOffer("peer", "f1");
    expect(mocks.invoke).toHaveBeenCalledWith("accept_file_offer", { peerId: "peer", fileId: "f1" });
    emit("dm-file-progress", { peer_id: "peer", file_id: "f1", received: 4, total: 10 });
    expect(msg).toMatchObject({ status: "receiving", received: 4, total: 10 });

    emit("dm-file-saved", { peer_id: "peer", file_id: "f1", local_path: "/dl/a.txt" });
    expect(msg).toMatchObject({ status: "completed", localPath: "/dl/a.txt" });
  });

  it("marks an outgoing file rejected with its reason, whatever its local path", async () => {
    backend({
      pick_and_send_file: () => row({ id: "f2", kind: "file", status: "offered", fileName: "b.pdf", localPath: "/home/b.pdf" }),
    });
    const dm = await freshDM();
    const msg = (await dm.sendFile("peer"))!;
    expect(mocks.invoke).toHaveBeenCalledWith("pick_and_send_file", { peerId: "peer" });

    emit("dm-file-transfer-failed", { peer_id: "peer", file_id: "f2", reason: "declined" });

    expect(msg).toMatchObject({ status: "rejected", failReason: "declined" });
  });

  it("treats a cancelled desktop picker as a no-op", async () => {
    backend({ pick_and_send_file: () => null });
    const dm = await freshDM();

    await expect(dm.sendFile("peer")).resolves.toBeNull();
    expect(dm.conversations.value.peer ?? []).toHaveLength(0);
  });

  it("stages files through the webview on mobile and enforces the size cap", async () => {
    mocks.platform.mockReturnValue("android");
    backend({ send_staged_file: ({ name }) => row({ id: "f3", kind: "file", status: "offered", fileName: name }) });
    const dm = await freshDM();

    const pick = (file: File) => {
      const original = HTMLInputElement.prototype.click;
      HTMLInputElement.prototype.click = function (this: HTMLInputElement) {
        Object.defineProperty(this, "files", { value: [file], configurable: true });
        this.dispatchEvent(new Event("change"));
      };
      return () => { HTMLInputElement.prototype.click = original; };
    };

    let restore = pick(new File(["hello"], "note.txt"));
    const msg = await dm.sendFile("peer");
    restore();
    expect(msg?.id).toBe("f3");
    expect(mocks.invoke).toHaveBeenCalledWith("send_staged_file", {
      peerId: "peer", name: "note.txt", bytesBase64: btoa("hello"),
    });

    const big = new File(["x"], "big.bin");
    Object.defineProperty(big, "size", { value: 60 * 1024 * 1024 });
    restore = pick(big);
    await expect(dm.sendFile("peer")).rejects.toThrow(/too large/);
    restore();
  });

  it("rolls back listener registration so a later call can retry", async () => {
    vi.resetModules();
    mocks.handlers.clear();
    const { listen } = await import("@tauri-apps/api/event");
    vi.mocked(listen).mockRejectedValueOnce(new Error("no ipc"));
    backend();
    const { useDM } = await import("./useDM");
    useDM();
    await vi.waitFor(() => expect(mocks.handlers.size).toBe(0));

    useDM();
    await vi.waitFor(() => expect(mocks.handlers.has("dm-received")).toBe(true));
  });

  it("reloads from the new identity's store after an identity change", async () => {
    backend();
    const dm = await freshDM();
    emit("dm-received", { peer_id: "a", isRequest: false, message: { type: "text" }, stored: row({ id: "1", peerId: "a", direction: "in" }) });
    expect(dm.totalUnread.value).toBe(1);

    await Promise.all(mocks.identityHandlers.map(handler => handler()));

    expect(dm.totalUnread.value).toBe(0);
    expect(dm.conversationList.value).toHaveLength(0);
  });
});

describe("useDM Android notifications", () => {
  const bridge = { notifyMessage: vi.fn(), cancelMessageNotification: vi.fn() };
  const win = window as unknown as { __NAFAQ_ANDROID__?: typeof bridge };
  let hidden = true;

  beforeEach(() => {
    mocks.invoke.mockReset();
    backend();
    bridge.notifyMessage.mockReset();
    bridge.cancelMessageNotification.mockReset();
    mocks.settings.value.notificationsEnabled = true;
    mocks.blocked.clear();
    hidden = true;
    win.__NAFAQ_ANDROID__ = bridge;
    vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
  });

  afterEach(() => {
    delete win.__NAFAQ_ANDROID__;
    vi.restoreAllMocks();
  });

  const text = (content: string, peerId = "layla", id = "t1") =>
    ({ peer_id: peerId, message: { type: "text" }, stored: row({ id, peerId, direction: "in", content }) });

  it("notifies texts and file offers while hidden, once per message", async () => {
    await freshDM();
    emit("dm-received", text("  salam  "));
    emit("dm-received", text("  salam  "));
    emit("dm-file-offered", { peer_id: "layla", message: row({ id: "f1", peerId: "layla", direction: "in", kind: "file", fileName: "a.pdf", status: "offered" }) });

    expect(bridge.notifyMessage.mock.calls).toEqual([
      ["Layla", "salam", "layla"],
      ["Layla", "Sent a file: a.pdf", "layla"],
    ]);
  });

  it("truncates long previews", async () => {
    await freshDM();
    emit("dm-received", text("x".repeat(150)));
    expect(bridge.notifyMessage).toHaveBeenCalledWith("Layla", `${"x".repeat(100)}…`, "layla");
  });

  it("stays quiet when visible, disabled, blocked or off Android", async () => {
    await freshDM();
    hidden = false;
    emit("dm-received", text("visible", "layla", "1"));
    hidden = true;
    mocks.settings.value.notificationsEnabled = false;
    emit("dm-received", text("disabled", "layla", "2"));
    mocks.settings.value.notificationsEnabled = true;
    mocks.blocked.add("layla");
    emit("dm-received", text("blocked", "layla", "3"));
    mocks.blocked.clear();
    delete win.__NAFAQ_ANDROID__;
    expect(() => emit("dm-received", text("desktop", "layla", "4"))).not.toThrow();

    expect(bridge.notifyMessage).not.toHaveBeenCalled();
  });

  it("clears a conversation's notification when it is opened", async () => {
    const dm = await freshDM();
    await dm.openConversation("layla");
    expect(bridge.cancelMessageNotification).toHaveBeenCalledWith("layla");
  });
});
