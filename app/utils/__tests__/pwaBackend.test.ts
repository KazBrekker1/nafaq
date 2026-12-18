import { describe, expect, it, vi } from "vitest";
import { createPwaBackend, type WasmNodeLike } from "../pwaBackend";

describe("pwaBackend", () => {
  it("initializes identity, contacts, DMs, search, pagination, and delete", async () => {
    const backend = createPwaBackend({ disableWasm: true });

    const info = (await backend.invoke("get_node_info")) as { id: string; relayStatus: string };
    expect(info.id).toHaveLength(64);
    expect(info.relayStatus).toBe("online");

    const peerId = "a".repeat(64);
    const otherPeer = "c".repeat(64);
    await backend.invoke("add_contact", {
      contact: {
        node_id: peerId,
        display_name: "Alice",
        added_at: 1000,
        last_seen: 1000,
        source: "manual",
        blocked: false,
      },
    });
    const contacts = (await backend.invoke("get_contacts")) as Array<{
      node_id: string;
      display_name: string;
      added_at: number;
    }>;
    expect(contacts).toHaveLength(1);
    expect(contacts[0]?.node_id).toBe(peerId);
    expect(contacts[0]?.display_name).toBe("Alice");
    // Second-based timestamps are normalized to milliseconds.
    expect(contacts[0]?.added_at).toBe(1_000_000);

    const msg1 = (await backend.invoke("send_dm_text", { peerId, content: "Hello Nafaq" })) as { id: string };
    await backend.invoke("send_dm_text", { peerId, content: "Second message", replyToId: msg1.id });
    const otherMsg = (await backend.invoke("send_dm_text", { peerId: otherPeer, content: "Global Nafaq hit" })) as {
      id: string;
    };

    const msgs = (await backend.invoke("get_dm_messages", { peerId, limit: 10 })) as Array<{ id: string; content: string }>;
    expect(msgs).toHaveLength(2);

    // Scoped search
    const hits = (await backend.invoke("search_dm_messages", { peerId, query: "nafaq" })) as Array<{ id: string }>;
    expect(hits).toHaveLength(1);
    expect(hits[0]?.id).toBe(msg1.id);

    // Global search (no peerId), descending order, respects limit
    const globalHits = (await backend.invoke("search_dm_messages", { query: "nafaq", limit: 1 })) as Array<{
      id: string;
    }>;
    expect(globalHits).toHaveLength(1);
    expect(globalHits[0]?.id).toBe(otherMsg.id);

    // delete_dm_message respects peerId when provided
    expect(await backend.invoke("delete_dm_message", { peerId: otherPeer, messageId: msg1.id })).toBe(false);
    expect(await backend.invoke("delete_dm_message", { peerId, messageId: msg1.id })).toBe(true);
    const remaining = (await backend.invoke("get_dm_messages", { peerId, limit: 10 })) as Array<{ id: string }>;
    expect(remaining).toHaveLength(1);
  });

  it("supports voice notes, group DMs (GroupRoomSummary shape), call history, and event listeners", async () => {
    const backend = createPwaBackend({ disableWasm: true });
    const info = (await backend.invoke("get_node_info")) as { id: string };
    const peerId = "b".repeat(64);
    const bobId = "d".repeat(64);

    await backend.invoke("add_contact", {
      contact: { node_id: peerId, display_name: "Layla", source: "manual" },
    });

    // Event bus listen + emit + unlisten
    const onEvent = vi.fn();
    const cbId = backend.transformCallback(onEvent);
    const eventId = (await backend.invoke("plugin:event|listen", {
      event: "dm-received",
      handler: cbId,
    })) as number;
    backend.emit("dm-received", { id: "ev-1" });
    expect(onEvent).toHaveBeenCalledTimes(1);
    await backend.invoke("plugin:event|unlisten", { event: "dm-received", eventId });
    backend.emit("dm-received", { id: "ev-2" });
    expect(onEvent).toHaveBeenCalledTimes(1);

    // Voice note roundtrip (using exact useDM arg names: audioBase64 / pathOrId)
    const vn = (await backend.invoke("send_voice_note", {
      peerId,
      audioBase64: "AAAA",
      mime: "audio/webm",
      durationMs: 2400,
    })) as { localPath: string; status: string };
    expect(vn.status).toBe("delivered");
    const loaded = (await backend.invoke("read_voice_note", { pathOrId: vn.localPath })) as {
      dataBase64: string;
      mime: string;
    };
    expect(loaded).toEqual({ dataBase64: "AAAA", mime: "audio/webm" });

    // Group DM create + send + add member + leave (Rust GroupRoomSummary shape)
    const onRoomUpdated = vi.fn();
    const roomCbId = backend.transformCallback(onRoomUpdated);
    await backend.invoke("plugin:event|listen", { event: "group-room-updated", handler: roomCbId });

    const room = (await backend.invoke("create_group_room", {
      name: "Core Team",
      memberPeerIds: [peerId],
    })) as {
      id: string;
      name: string;
      createdBy: string;
      createdAt: number;
      updatedAt: number;
      members: Array<{ peerId: string; displayName?: string | null; joinedAt?: number }>;
      lastMessage: { content: string } | null;
    };
    expect(room.name).toBe("Core Team");
    expect(room.createdBy).toBe(info.id);
    expect(room.createdAt).toBeGreaterThan(1e12);
    expect(room.members.map((m) => m.peerId)).toEqual([info.id, peerId]);
    expect(room.members.find((m) => m.peerId === peerId)?.displayName).toBe("Layla");
    expect(room.lastMessage).toBeNull();
    expect(onRoomUpdated).toHaveBeenCalledTimes(1);

    await backend.invoke("send_group_message", { roomId: room.id, content: "Welcome!" });
    const summaries = (await backend.invoke("list_group_rooms")) as Array<typeof room>;
    expect(summaries[0]?.lastMessage?.content).toBe("Welcome!");

    const updated = (await backend.invoke("add_group_member", { roomId: room.id, peerId: bobId })) as typeof room;
    expect(updated.members.map((m) => m.peerId)).toContain(bobId);
    expect(onRoomUpdated).toHaveBeenCalledTimes(2);

    const gmsgs = (await backend.invoke("list_group_messages", { roomId: room.id })) as Array<{ content: string }>;
    expect(gmsgs.map((m) => m.content)).toEqual(["Welcome!"]);

    // Call history sorted descending and preserved across delete_conversation
    await backend.invoke("record_call_event", {
      peerId,
      direction: "out",
      status: "answered",
      video: false,
      durationSecs: 45,
      timestamp: 1_700_000_000_000,
    });
    await backend.invoke("record_call_event", {
      peerId,
      direction: "in",
      status: "missed",
      video: true,
      durationSecs: 0,
      timestamp: 1_700_000_005_000,
    });
    const history = (await backend.invoke("list_call_history", { peerId })) as Array<{
      durationSecs: number;
      timestamp: number;
    }>;
    expect(history.map((h) => h.timestamp)).toEqual([1_700_000_005_000, 1_700_000_000_000]);

    // delete_conversation removes messages + voiceNotes, keeps callHistory
    await backend.invoke("delete_conversation", { peerId });
    expect(await backend.invoke("get_dm_messages", { peerId })).toEqual([]);
    await expect(backend.invoke("read_voice_note", { pathOrId: vn.localPath })).rejects.toThrow();
    expect(((await backend.invoke("list_call_history", { peerId })) as unknown[]).length).toBe(2);
  });

  it("supports get_settings/update_settings, set_pinned_name, get_share_address, parse_contact_address, and relay setup URIs", async () => {
    const backend = createPwaBackend({ disableWasm: true });
    const info = (await backend.invoke("get_node_info")) as { id: string };

    // Settings persistence
    const initialSettings = (await backend.invoke("get_settings")) as {
      theme: string;
      notificationsEnabled: boolean;
      dataSaver: boolean;
    };
    expect(initialSettings.theme).toBe("system");
    expect(initialSettings.notificationsEnabled).toBe(true);

    await backend.invoke("update_settings", { settings: { theme: "dark", dataSaver: true } });
    const updatedSettings = (await backend.invoke("get_settings")) as typeof initialSettings;
    expect(updatedSettings.theme).toBe("dark");
    expect(updatedSettings.dataSaver).toBe(true);
    expect(updatedSettings.notificationsEnabled).toBe(true);

    // Pinned name set and clear
    await backend.invoke("set_pinned_name", { name: "Yoss", pinned: true });
    expect(await backend.invoke("get_pinned_name")).toBe("Yoss");
    await backend.invoke("set_pinned_name", { name: "Yoss", pinned: false });
    expect(await backend.invoke("get_pinned_name")).toBeNull();
    await backend.invoke("set_pinned_name", { name: "Yoss", pinned: true });

    // Share address on default relay
    const defaultShare = (await backend.invoke("get_share_address")) as {
      address: string;
      nodeId: string;
      relayUrl: string;
      isCustomRelay: boolean;
    };
    expect(defaultShare).toEqual({
      address: info.id,
      nodeId: info.id,
      relayUrl: "https://iroh-relay.sanad.ink",
      isCustomRelay: false,
    });

    // Save custom relay, export setup URI, parse it back, switch to it
    await expect(backend.invoke("save_relay_preset", { id: "default", name: "Hack", url: "https://x.test" })).rejects.toThrow();
    await expect(backend.invoke("delete_relay_preset", { id: "default" })).rejects.toThrow();

    await backend.invoke("save_relay_preset", {
      id: "family",
      name: "Family Relay",
      url: "https://relay.example.com/",
      authToken: "secret-tok",
    });

    const uri = (await backend.invoke("export_relay_setup_uri", {
      id: "family",
      includeContact: true,
    })) as string;
    expect(uri.startsWith("nafaq-relay-v1:")).toBe(true);

    const parsedUri = (await backend.invoke("parse_relay_setup_uri", { uri })) as {
      url: string;
      name: string | null;
      authToken: string | null;
      contactNodeId: string | null;
      contactName: string | null;
    };
    expect(parsedUri).toEqual({
      url: "https://relay.example.com",
      name: "Family Relay",
      authToken: "secret-tok",
      contactNodeId: info.id,
      contactName: "Yoss",
    });

    await expect(backend.invoke("parse_relay_setup_uri", { uri: "nafaq-relay-v1:%%%" })).rejects.toThrow();

    await backend.invoke("switch_relay", { id: "family" });
    const customShare = (await backend.invoke("get_share_address")) as typeof defaultShare;
    expect(customShare).toEqual({
      address: `nafaq:${info.id}@relay.example.com`,
      nodeId: info.id,
      relayUrl: "https://relay.example.com",
      isCustomRelay: true,
    });

    // parse_contact_address: raw hex, nafaq:, nafaq://, default relay -> null, invalid rejected
    const peerHex = "e".repeat(64);
    expect(await backend.invoke("parse_contact_address", { input: peerHex.toUpperCase() })).toEqual({
      nodeId: peerHex,
      relayUrl: null,
    });
    expect(
      await backend.invoke("parse_contact_address", { input: `nafaq://${peerHex}@relay.example.com` }),
    ).toEqual({
      nodeId: peerHex,
      relayUrl: "https://relay.example.com",
    });
    expect(
      await backend.invoke("parse_contact_address", { input: `nafaq:${peerHex}@iroh-relay.sanad.ink` }),
    ).toEqual({
      nodeId: peerHex,
      relayUrl: null,
    });
    await expect(backend.invoke("parse_contact_address", { input: "not-a-valid-node-id" })).rejects.toThrow();
  });

  it("emits canonical call events, enforces contact trust, deduplicates incoming messages, and handles retry failures", async () => {
    let fireWasmEvent!: (json: string) => void;
    const sendDmJson = vi.fn(async () => JSON.stringify({ status: "delivered" }));
    const shutdown = vi.fn(async () => {});
    const selfId = "1".repeat(64);
    const trustedPeer = "2".repeat(64);
    const strangerPeer = "3".repeat(64);

    const mockNode: WasmNodeLike = {
      node_id: () => selfId,
      secret_key_hex: () => "f".repeat(64),
      relay_url: () => "https://iroh-relay.sanad.ink",
      send_dm_json: sendDmJson,
      shutdown,
    };

    const backend = createPwaBackend({
      wasmNodeFactory: async (onEvent) => {
        fireWasmEvent = onEvent;
        return mockNode;
      },
    });

    // Boot wasm node
    await backend.invoke("get_node_info");
    await vi.waitFor(() => expect(fireWasmEvent).toBeTypeOf("function"));

    // Listen for call-decline-received, call-cancel-received, call-invite-received, dm-status-changed, group-room-updated
    const received = new Map<string, unknown[]>();
    for (const evName of [
      "call-decline-received",
      "call-cancel-received",
      "call-invite-received",
      "dm-received",
      "dm-status-changed",
      "group-room-updated",
      "group-message-received",
    ]) {
      const list: unknown[] = [];
      received.set(evName, list);
      const cb = backend.transformCallback((evt) => list.push((evt as { payload: unknown }).payload));
      await backend.invoke("plugin:event|listen", { event: evName, handler: cb });
    }

    // Call decline & cancel emit exact Rust/useCall event names
    fireWasmEvent(JSON.stringify({ type: "call_decline_received", peer_id: trustedPeer }));
    fireWasmEvent(JSON.stringify({ type: "call_cancel_received", peer_id: trustedPeer }));
    expect(received.get("call-decline-received")).toEqual([{ peer_id: trustedPeer }]);
    expect(received.get("call-cancel-received")).toEqual([{ peer_id: trustedPeer }]);

    // Stranger cannot send voice notes, group invites, group messages, or call invites
    fireWasmEvent(JSON.stringify({ type: "call_invite_received", peer_id: strangerPeer, ticket: "t1" }));
    fireWasmEvent(
      JSON.stringify({
        type: "dm_received",
        peer_id: strangerPeer,
        message: { type: "voice_note", id: "vn-stranger", data_base64: "AA==", mime: "audio/webm" },
      }),
    );
    fireWasmEvent(
      JSON.stringify({
        type: "dm_received",
        peer_id: strangerPeer,
        message: { type: "group_invite", room_id: "r-stranger", room_name: "Spam", members: [strangerPeer] },
      }),
    );
    expect(received.get("call-invite-received")).toHaveLength(0);
    expect(received.get("dm-received")).toHaveLength(0);
    expect(received.get("group-room-updated")).toHaveLength(0);

    // Trust peer and verify events + deduplication + group_invite updates
    await backend.invoke("add_contact", {
      contact: { node_id: trustedPeer, display_name: "Trusted", source: "manual" },
    });

    fireWasmEvent(JSON.stringify({ type: "call_invite_received", peer_id: trustedPeer, ticket: "t2" }));
    expect(received.get("call-invite-received")).toEqual([{ peer_id: trustedPeer, ticket: "t2" }]);

    // Incoming text deduplication by ID
    const dmPayload = JSON.stringify({
      type: "dm_received",
      peer_id: trustedPeer,
      message: { type: "text", id: "dup-1", content: "hi", timestamp: 1_700_000_000_000 },
    });
    fireWasmEvent(dmPayload);
    fireWasmEvent(dmPayload);
    expect(received.get("dm-received")).toHaveLength(1);

    // Incoming group_invite creates then updates existing room
    fireWasmEvent(
      JSON.stringify({
        type: "dm_received",
        peer_id: trustedPeer,
        message: {
          type: "group_invite",
          room_id: "room-sync",
          room_name: "V1",
          members: [trustedPeer],
          timestamp: 1_700_000_000_000,
        },
      }),
    );
    fireWasmEvent(
      JSON.stringify({
        type: "dm_received",
        peer_id: trustedPeer,
        message: {
          type: "group_invite",
          room_id: "room-sync",
          room_name: "V2",
          members: [trustedPeer, strangerPeer],
          timestamp: 1_700_000_001_000,
        },
      }),
    );
    const rooms = (await backend.invoke("list_group_rooms")) as Array<{
      id: string;
      name: string;
      members: Array<{ peerId: string }>;
    }>;
    expect(rooms).toHaveLength(1);
    expect(rooms[0]?.name).toBe("V2");
    expect(rooms[0]?.members.map((m) => m.peerId)).toContain(strangerPeer);

    // retry_dm_message marks failed + emits dm-status-changed on send error
    sendDmJson.mockRejectedValueOnce(new Error("relay unreachable"));
    const sent = (await backend.invoke("send_dm_text", { peerId: trustedPeer, content: "ping" })) as { id: string };
    await vi.waitFor(() =>
      expect(received.get("dm-status-changed")).toContainEqual(
        expect.objectContaining({ id: sent.id, status: "failed" }),
      ),
    );

    sendDmJson.mockRejectedValueOnce(new Error("still offline"));
    const retried = (await backend.invoke("retry_dm_message", { id: sent.id })) as {
      status: string;
      failReason: string | null;
    };
    expect(retried.status).toBe("failed");
    expect(retried.failReason).toContain("still offline");

    // send_dm supports call_invite
    sendDmJson.mockClear();
    await backend.invoke("send_dm", {
      peerId: trustedPeer,
      message: { type: "call_invite", ticket: "call-ticket" },
    });
    expect(sendDmJson).toHaveBeenCalledTimes(1);
  });
});
