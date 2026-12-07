import { invoke } from "@tauri-apps/api/core";
import { truncateNodeId } from "~/utils/format";
import { onIdentityChanged } from "./useNodeRuntime";

// messages.rs Contact (snake_case fields).
export interface Contact {
  node_id: string;
  display_name: string;
  added_at: number;
  last_seen: number;
  source: "call" | "manual";
  blocked?: boolean;
}

const contacts = ref<Contact[]>([]);
// Startup load, shared by the many useContacts() callers. Reset on failure so
// the next caller retries.
let initialLoad: Promise<void> | null = null;
// Bumped by every write to `contacts`, so a slower, older get_contacts
// response can never overwrite a newer list.
let revision = 0;

async function fetchContacts(): Promise<boolean> {
  const token = ++revision;
  try {
    const list = await invoke<Contact[]>("get_contacts");
    if (token === revision) contacts.value = list;
    return true;
  } catch (e) {
    console.warn("[contacts] get_contacts failed:", e);
    return false;
  }
}

// Every contact mutation returns the updated list; fall back to a fresh
// fetch (never a possibly-stale in-flight one) if a backend doesn't.
async function applyMutationResult(result: unknown) {
  if (Array.isArray(result)) {
    revision += 1;
    contacts.value = result as Contact[];
  } else {
    await fetchContacts();
  }
}

// A new identity has its own contact book.
onIdentityChanged(async () => {
  contacts.value = [];
  await fetchContacts();
});

export function useContacts() {
  // Adding someone trusts them (the backend clears `blocked`).
  async function add(contact: Contact) {
    await applyMutationResult(await invoke<Contact[] | null>("add_contact", {
      contact: { ...contact, blocked: false },
    }));
  }

  async function remove(nodeId: string) {
    try {
      await applyMutationResult(await invoke<Contact[] | null>("remove_contact", { nodeId }));
    } catch (e) {
      // Backend still has the contact; reload instead of showing a ghost removal.
      console.warn("[contacts] remove failed:", e);
      await fetchContacts();
      throw e;
    }
  }

  async function rename(nodeId: string, displayName: string) {
    await applyMutationResult(await invoke<Contact[] | null>("rename_contact", {
      nodeId,
      displayName: displayName.trim(),
    }));
  }

  // Blocking an unknown peer (a message request) is allowed too: the backend
  // records it as a blocked contact so its DMs are refused.
  async function setBlocked(nodeId: string, blocked: boolean) {
    await applyMutationResult(await invoke<Contact[] | null>("set_contact_blocked", { nodeId, blocked }));
  }

  async function starFromCall(nodeId: string, displayName: string) {
    await add({
      node_id: nodeId,
      display_name: displayName,
      added_at: Date.now(),
      last_seen: Date.now(),
      source: "call",
    });
  }

  function find(nodeId: string): Contact | undefined {
    return contacts.value.find(c => c.node_id === nodeId);
  }

  // A saved, non-blocked contact.
  function isContact(nodeId: string): boolean {
    const contact = find(nodeId);
    return Boolean(contact && !contact.blocked);
  }

  function isBlocked(nodeId: string): boolean {
    return find(nodeId)?.blocked === true;
  }

  function displayName(nodeId: string): string {
    const contact = find(nodeId);
    if (contact?.display_name) return contact.display_name;
    return truncateNodeId(nodeId);
  }

  initialLoad ??= fetchContacts().then((ok) => {
    if (!ok) initialLoad = null;
  });

  return {
    contacts, add, remove, rename, setBlocked, starFromCall,
    find, isContact, isBlocked, displayName, refresh: fetchContacts,
  };
}
