import { beforeEach, describe, expect, it, vi } from "vitest";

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
vi.mock("./useNodeRuntime", () => ({ onIdentityChanged: () => () => {} }));

const layla = { node_id: "layla", display_name: "Layla", added_at: 1, last_seen: 1, source: "manual" as const };
const omar = { node_id: "omar", display_name: "Omar", added_at: 1, last_seen: 1, source: "manual" as const };

async function freshContacts() {
  vi.resetModules();
  mocks.handlers.clear();
  const { useContacts } = await import("./useContacts");
  const api = useContacts();
  await vi.waitFor(() => expect(api.contacts.value).toHaveLength(2));
  await vi.waitFor(() => expect(mocks.handlers.has("contact-relay-updated")).toBe(true));
  return api;
}

describe("useContacts relay updates", () => {
  beforeEach(() => {
    mocks.invoke.mockReset();
    mocks.invoke.mockImplementation(async (cmd: string) => (cmd === "get_contacts" ? [layla, omar] : undefined));
  });

  it("patches the matching contact's relay live", async () => {
    const { contacts } = await freshContacts();

    mocks.handlers.get("contact-relay-updated")!({
      payload: { peer_id: "layla", relay_url: "https://relay.layla.net", updated_at: 42 },
    });

    expect(contacts.value.find(c => c.node_id === "layla")).toMatchObject({
      relay_url: "https://relay.layla.net",
      relay_updated_at: 42,
    });
    expect(contacts.value.find(c => c.node_id === "omar")?.relay_url).toBeUndefined();
  });

  it("clears the relay when a contact moves back to the default relay", async () => {
    const { contacts } = await freshContacts();
    const emit = mocks.handlers.get("contact-relay-updated")!;

    emit({ payload: { peer_id: "layla", relay_url: "https://relay.layla.net", updated_at: 1 } });
    emit({ payload: { peer_id: "layla", relay_url: null, updated_at: 2 } });

    expect(contacts.value.find(c => c.node_id === "layla")).toMatchObject({ relay_url: null, relay_updated_at: 2 });
  });

  it("registers the listener once across callers", async () => {
    const { listen } = await import("@tauri-apps/api/event");
    const api = await freshContacts();
    vi.mocked(listen).mockClear();
    const { useContacts } = await import("./useContacts");
    useContacts();
    useContacts();
    expect(listen).not.toHaveBeenCalled();
    expect(api.contacts.value).toHaveLength(2);
  });
});
