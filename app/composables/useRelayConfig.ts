import { invoke } from "@tauri-apps/api/core";
import { ref } from "vue";
import { onIdentityChanged } from "./useNodeRuntime";

// commands.rs relay commands (all camelCase).
export const DEFAULT_RELAY_ID = "default";
export const RELAY_SETUP_PREFIX = "nafaq-relay-v1:";

export type RelayProbeErrorKind =
  | "invalid_url" | "blocked_host" | "no_answer" | "not_a_relay" | "old_protocol" | "access_denied";

export interface RelayPreset {
  id: string;
  name: string;
  url: string;
  hasToken: boolean;
  isDefault: boolean;
}

export interface RelayConfigSnapshot {
  activeId: string;
  activeUrl: string;
  isCustom: boolean;
  presets: RelayPreset[];
  inCall: boolean;
  onlineContacts: Array<{ nodeId: string; displayName: string }>;
  offlineContactCount: number;
}

export interface RelayProbeResult {
  ok: boolean;
  normalizedUrl: string | null;
  tlsOk: boolean;
  publicHostOk: boolean;
  protocolVersion: string | null;
  accessOk: boolean;
  rttMs: number | null;
  errorKind: RelayProbeErrorKind | null;
  errorMessage: string | null;
}

export interface ParsedRelaySetup {
  url: string;
  name: string | null;
  authToken: string | null;
  contactNodeId: string | null;
  contactName: string | null;
}

export interface ParsedContactAddress {
  nodeId: string;
  relayUrl: string | null;
}

export interface ShareAddress {
  address: string;
  nodeId: string;
  relayUrl: string;
  isCustomRelay: boolean;
}

const config = ref<RelayConfigSnapshot | null>(null);
let revision = 0;

async function apply(request: Promise<RelayConfigSnapshot>): Promise<RelayConfigSnapshot> {
  const token = ++revision;
  const next = await request;
  if (token === revision) config.value = next;
  return next;
}

const refresh = () => apply(invoke<RelayConfigSnapshot>("get_relay_config"));

const offIdentityChanged = onIdentityChanged(async () => {
  revision += 1;
  config.value = null;
  try {
    await refresh();
  } catch {
    // Best-effort refresh on identity change.
  }
});

export function useRelayConfig() {
  return {
    config,
    refresh,
    probe: (url: string, authToken?: string | null) =>
      invoke<RelayProbeResult>("probe_relay", { url: url.trim(), authToken: authToken || null }),
    savePreset: (name: string, url: string, authToken?: string | null, id?: string | null) =>
      apply(invoke("save_relay_preset", { name: name.trim(), url: url.trim(), authToken: authToken || null, id: id ?? null })),
    deletePreset: (id: string) => apply(invoke("delete_relay_preset", { id })),
    // The backend swaps relays even mid-call, which would drop the call:
    // check against a fresh snapshot first.
    async switchRelay(id: string) {
      if ((await refresh()).inCall) throw new Error("Can't switch relays during a call.");
      return apply(invoke("switch_relay", { id }));
    },
    exportSetupUri: (id: string, includeContact: boolean) =>
      invoke<string>("export_relay_setup_uri", { id, includeContact }),
    parseSetupUri: (uri: string) => invoke<ParsedRelaySetup>("parse_relay_setup_uri", { uri: uri.trim() }),
    parseContactAddress: (input: string) =>
      invoke<ParsedContactAddress>("parse_contact_address", { input: input.trim() }),
    getShareAddress: () => invoke<ShareAddress>("get_share_address"),
  };
}

if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    offIdentityChanged();
    revision += 1;
    config.value = null;
  });
}
