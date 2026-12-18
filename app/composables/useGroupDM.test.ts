import { beforeEach, describe, expect, it, vi } from "vitest";
import type { GroupMessage, GroupRoomSummary } from "./useGroupDM";

type Handler = (event: { payload: unknown }) => void;

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  handlers: new Map<string, Handler>(),
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: Handler) => {
    mocks.handlers.set(name, handler);
    return () => mocks.handlers.delete(name);
  }),
}));
vi.mock("./useNodeRuntime", () => ({
  onIdentityChanged: () => () => {},
}));

function sampleRoom(overrides: Partial<GroupRoomSummary> = {}): GroupRoomSummary {
  return {
    id: "room-1",
    name: "Core",
    createdBy: "me",
    createdAt: 100,
    updatedAt: 100,
    members: [{ peerId: "me" }, { peerId: "alice" }],
    lastMessage: null,
    ...overrides,
  };
}

function sampleMsg(overrides: Partial<GroupMessage> = {}): GroupMessage {
  return {
    id: "g1",
    roomId: "room-1",
    senderId: "alice",
    senderName: "Alice",
    content: "hey all",
    timestamp: 200,
    ...overrides,
  };
}

async function freshGroupDM() {
  vi.resetModules();
  mocks.handlers.clear();
  const { useGroupDM } = await import("./useGroupDM");
  const api = useGroupDM();
  await vi.waitFor(() => expect(mocks.handlers.has("group-message-received")).toBe(true));
  return api;
}

describe("useGroupDM", () => {
  beforeEach(() => {
    mocks.invoke.mockReset();
    vi.spyOn(console, "warn").mockImplementation(() => {});
  });

  it("hydrates rooms and handles incoming group events", async () => {
    mocks.invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "list_group_rooms") return [sampleRoom()];
      return undefined;
    });

    const group = await freshGroupDM();
    await vi.waitFor(() => expect(group.rooms.value).toHaveLength(1));

    mocks.handlers.get("group-message-received")!({
      payload: { type: "group_message_received", room_id: "room-1", message: sampleMsg() },
    });

    expect(group.messagesByRoom.value["room-1"]).toHaveLength(1);
    expect(group.rooms.value[0]?.lastMessage?.content).toBe("hey all");
  });

  it("creates, sends messages, adds members, and leaves rooms", async () => {
    const created = sampleRoom({ id: "room-2", name: "Crew" });
    const sent = sampleMsg({ id: "g2", roomId: "room-2", senderId: "me", content: "hello" });
    const withBob = sampleRoom({ id: "room-2", name: "Crew", members: [{ peerId: "me" }, { peerId: "alice" }, { peerId: "bob" }] });

    mocks.invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "list_group_rooms") return [];
      if (cmd === "create_group_room") return created;
      if (cmd === "send_group_message") return sent;
      if (cmd === "add_group_member") return withBob;
      if (cmd === "leave_group_room") return undefined;
      return undefined;
    });

    const group = await freshGroupDM();
    await group.createRoom("Crew", ["alice"]);
    expect(group.rooms.value.map(r => r.id)).toEqual(["room-2"]);

    await group.sendMessage("room-2", "hello");
    expect(group.messagesByRoom.value["room-2"]?.[0]?.content).toBe("hello");

    await group.addMember("room-2", "bob");
    expect(group.rooms.value[0]?.members).toHaveLength(3);

    await group.leaveRoom("room-2");
    expect(group.rooms.value).toHaveLength(0);
  });
});
