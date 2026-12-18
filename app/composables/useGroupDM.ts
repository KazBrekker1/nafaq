import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { computed, ref } from "vue";
import { onIdentityChanged } from "./useNodeRuntime";

export interface GroupMember {
  peerId: string;
  displayName?: string | null;
  joinedAt?: number;
  role?: string;
}

export interface GroupMessage {
  id: string;
  roomId: string;
  senderId: string;
  senderName?: string | null;
  content: string;
  replyToId?: string | null;
  timestamp: number;
}

export interface GroupRoomSummary {
  id: string;
  name: string;
  createdBy: string;
  createdAt: number;
  updatedAt: number;
  members: GroupMember[];
  lastMessage?: GroupMessage | null;
}

const GROUP_PAGE_SIZE = 100;

const rooms = ref<GroupRoomSummary[]>([]);
const messagesByRoom = ref<Record<string, GroupMessage[]>>({});
const hasMoreByRoom = ref<Record<string, boolean>>({});

let listenersPromise: Promise<void> | null = null;
let hydratePromise: Promise<void> | null = null;
let groupUnlisteners: UnlistenFn[] = [];

const sortedRooms = computed(() =>
  [...rooms.value].sort((a, b) => {
    const aTs = a.lastMessage?.timestamp ?? a.updatedAt ?? a.createdAt;
    const bTs = b.lastMessage?.timestamp ?? b.updatedAt ?? b.createdAt;
    return bTs - aTs;
  }),
);

function upsertRoom(room: GroupRoomSummary) {
  const idx = rooms.value.findIndex(r => r.id === room.id);
  if (idx >= 0) {
    rooms.value.splice(idx, 1, room);
  } else {
    rooms.value.push(room);
  }
}

function upsertMessage(roomId: string, msg: GroupMessage): boolean {
  const list = (messagesByRoom.value[roomId] ??= []);
  const existing = list.find(m => m.id === msg.id);
  if (existing) {
    Object.assign(existing, msg);
    return false;
  }
  let at = list.length;
  while (at > 0 && list[at - 1]!.timestamp > msg.timestamp) at -= 1;
  list.splice(at, 0, { ...msg });

  const room = rooms.value.find(r => r.id === roomId);
  if (room && (!room.lastMessage || msg.timestamp >= room.lastMessage.timestamp)) {
    room.lastMessage = { ...msg };
    room.updatedAt = Math.max(room.updatedAt, msg.timestamp);
  }
  return true;
}

function resetStore() {
  rooms.value = [];
  messagesByRoom.value = {};
  hasMoreByRoom.value = {};
}

async function fetchRoomsOrThrow(): Promise<GroupRoomSummary[]> {
  const list = (await invoke<GroupRoomSummary[]>("list_group_rooms")) ?? [];
  for (const room of list) {
    if (room?.id) upsertRoom(room);
  }
  return list;
}

async function listRooms(): Promise<GroupRoomSummary[]> {
  try {
    return await fetchRoomsOrThrow();
  } catch (e) {
    console.warn("[group-dm] list_group_rooms failed:", e);
    return [];
  }
}

function hydrate(): Promise<void> {
  hydratePromise ??= fetchRoomsOrThrow()
    .then(() => undefined)
    .catch((e) => {
      console.warn("[group-dm] hydrate list_group_rooms failed:", e);
      hydratePromise = null;
    });
  return hydratePromise;
}

async function registerListeners(): Promise<void> {
  const registrations: Array<Promise<UnlistenFn>> = [
    listen<{ type?: string; room?: GroupRoomSummary }>("group-room-updated", (event) => {
      const room = event.payload?.room;
      if (room?.id) upsertRoom(room);
    }),
    listen<{ type?: string; room_id?: string; message?: GroupMessage }>("group-message-received", (event) => {
      const roomId = event.payload?.room_id ?? event.payload?.message?.roomId;
      const message = event.payload?.message;
      if (roomId && message) upsertMessage(roomId, message);
    }),
  ];
  const settled = await Promise.allSettled(registrations);
  for (const r of settled) {
    if (r.status === "fulfilled") groupUnlisteners.push(r.value);
  }
  const failed = settled.find(r => r.status === "rejected");
  if (failed) throw (failed as PromiseRejectedResult).reason;
}

function destroyListeners() {
  for (const unlisten of groupUnlisteners.splice(0)) unlisten();
  listenersPromise = null;
}

function initGroupListeners(): Promise<void> {
  listenersPromise ??= registerListeners().catch((e) => {
    console.warn("[group-dm] listener init failed:", e);
    destroyListeners();
    throw e;
  });
  return listenersPromise.then(hydrate, () => {});
}

const offIdentityChanged = onIdentityChanged(async () => {
  resetStore();
  hydratePromise = null;
  await hydrate();
});

export function useGroupDM() {
  void initGroupListeners();

  async function createRoom(name: string, memberPeerIds: string[]): Promise<GroupRoomSummary> {
    const room = await invoke<GroupRoomSummary>("create_group_room", {
      name: name.trim(),
      memberPeerIds,
    });
    upsertRoom(room);
    return room;
  }

  async function loadMessages(roomId: string, limit = GROUP_PAGE_SIZE): Promise<void> {
    try {
      const rows = (await invoke<GroupMessage[]>("list_group_messages", { roomId, limit })) ?? [];
      for (const row of rows) upsertMessage(roomId, row);
      hasMoreByRoom.value[roomId] = rows.length >= limit;
    } catch (e) {
      console.warn("[group-dm] list_group_messages failed:", e);
    }
  }

  async function loadOlderMessages(roomId: string, limit = GROUP_PAGE_SIZE): Promise<number> {
    const oldest = messagesByRoom.value[roomId]?.[0];
    if (!oldest) return 0;
    try {
      const rows = (await invoke<GroupMessage[]>("list_group_messages", {
        roomId,
        limit,
        beforeTimestamp: oldest.timestamp,
      })) ?? [];
      let added = 0;
      for (const row of rows) {
        if (upsertMessage(roomId, row)) added += 1;
      }
      hasMoreByRoom.value[roomId] = rows.length >= limit;
      return added;
    } catch (e) {
      console.warn("[group-dm] list_group_messages (older) failed:", e);
      return 0;
    }
  }

  async function sendMessage(roomId: string, content: string, replyToId?: string): Promise<GroupMessage> {
    const args: Record<string, unknown> = { roomId, content };
    if (replyToId) args.replyToId = replyToId;
    const msg = await invoke<GroupMessage>("send_group_message", args);
    upsertMessage(roomId, msg);
    return msg;
  }

  async function addMember(roomId: string, peerId: string): Promise<GroupRoomSummary> {
    const room = await invoke<GroupRoomSummary>("add_group_member", { roomId, peerId });
    upsertRoom(room);
    return room;
  }

  async function leaveRoom(roomId: string): Promise<void> {
    await invoke("leave_group_room", { roomId });
    rooms.value = rooms.value.filter(r => r.id !== roomId);
    delete messagesByRoom.value[roomId];
    delete hasMoreByRoom.value[roomId];
  }

  return {
    rooms: sortedRooms,
    messagesByRoom,
    hasMoreByRoom,
    listRooms,
    createRoom,
    loadMessages,
    loadOlderMessages,
    sendMessage,
    addMember,
    leaveRoom,
  };
}

if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    offIdentityChanged();
    destroyListeners();
    hydratePromise = null;
    resetStore();
  });
}
