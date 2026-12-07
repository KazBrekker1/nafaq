<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { useClipboard } from "@vueuse/core";
import {
  useRelayConfig, type RelayPreset, type RelayProbeErrorKind, type RelayProbeResult,
} from "~/composables/useRelayConfig";

// Add or edit a custom relay: URL + optional access token, a real handshake
// probe, then save. A new relay goes on to the switch confirmation.
const { editing = null, prefill = null, nodeId = null } = defineProps<{
  /** The preset being edited; null adds a new one. */
  editing?: RelayPreset | null;
  /** Values from a scanned relay setup QR. */
  prefill?: { url: string; name?: string | null; authToken?: string | null } | null;
  nodeId?: string | null;
}>();
const emit = defineEmits<{ saved: [preset: RelayPreset]; cancel: [] }>();

const { probe: runProbe, savePreset, config } = useRelayConfig();
const { copy: copyNodeId, copied: nodeIdCopied } = useClipboard();

const url = ref(editing?.url ?? prefill?.url ?? "");
const name = ref(editing?.name ?? prefill?.name ?? "");
const token = ref(prefill?.authToken ?? "");
const showToken = ref(false);
const probing = ref(false);
const saving = ref(false);
const result = ref<RelayProbeResult | null>(null);
const error = ref<string | null>(null);

// Any change to what was tested invalidates the result.
watch([url, token], () => {
  result.value = null;
  error.value = null;
});

const FAILURES: Record<RelayProbeErrorKind, { title: string; detail: string; help: string }> = {
  no_answer: { title: "No answer", detail: "timed out", help: "Check the hostname and that the server is running with TCP 443 open." },
  not_a_relay: { title: "Not a relay", detail: "upgrade rejected", help: "The server answered HTTPS, but rejected the Iroh relay WebSocket upgrade." },
  old_protocol: { title: "Old protocol", detail: "no iroh-relay-v3", help: "Custom relays must run iroh-relay 1.6+ with relay_urls set, so V3 URL-bound handshakes prevent replay." },
  access_denied: { title: "Access denied", detail: "token / allowlist", help: "The relay rejected your handshake. Enter the group access token, or ask its owner to add your Node ID to the allowlist." },
  blocked_host: { title: "Blocked host", detail: "HTTP / private IP", help: "Relays must use public HTTPS hosts. Plain HTTP, localhost, LAN and link-local addresses are blocked." },
  invalid_url: { title: "Invalid address", detail: "not a URL", help: "Enter an https:// address, for example https://relay.example.com." },
};

const failure = computed(() => {
  const kind = result.value?.errorKind;
  return result.value && !result.value.ok && kind ? FAILURES[kind] : null;
});

const checks = computed(() => {
  const r = result.value;
  if (!r?.ok) return [];
  return [
    { label: "TLS & host", ok: r.tlsOk && r.publicHostOk, detail: "valid HTTPS · public IP" },
    { label: "Protocol", ok: !!r.protocolVersion, detail: r.protocolVersion ?? "—" },
    { label: "Access & RTT", ok: r.accessOk, detail: `handshake accepted${r.rttMs != null ? ` · ${r.rttMs} ms` : ""}` },
  ];
});

const isPrivate = computed(() => !!token.value.trim() || result.value?.errorKind === "access_denied");

async function test() {
  if (!url.value.trim() || probing.value) return;
  probing.value = true;
  error.value = null;
  try {
    result.value = await runProbe(url.value, token.value);
  } catch (e) {
    error.value = String(e);
  } finally {
    probing.value = false;
  }
}

// A scanned setup is tested straight away.
onMounted(() => {
  if (prefill) void test();
});

async function save() {
  const r = result.value;
  if (!r?.ok || saving.value) return;
  saving.value = true;
  error.value = null;
  try {
    const before = new Set(config.value?.presets.map(p => p.id));
    const snapshot = await savePreset(name.value, r.normalizedUrl ?? url.value, token.value, editing?.id);
    const saved = snapshot.presets.find(p => (editing ? p.id === editing.id : !before.has(p.id)));
    if (saved) emit("saved", saved);
  } catch (e) {
    error.value = String(e);
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <form class="space-y-3.5 rounded-md border border-(--nf-key-border) bg-module p-3.5" @submit.prevent="test">
    <div class="flex items-center gap-2">
      <p class="label">{{ editing ? "Edit relay" : "Add relay" }}</p>
      <span class="nf-rule" aria-hidden="true" />
      <span class="font-mono text-[10px] font-bold tracking-[0.1em] text-dimmed">{{ result?.ok ? "TESTED" : "UNSAVED" }}</span>
    </div>

    <UFormField label="Relay address" :ui="{ label: 'label mb-1.5' }">
      <div class="flex w-full gap-2">
        <UInput
          v-model="url"
          placeholder="https://relay.example.com"
          autocomplete="off"
          autocapitalize="off"
          spellcheck="false"
          class="min-w-0 flex-1"
          :ui="{ base: 'font-mono text-[13px]' }"
        />
        <UButton type="submit" color="neutral" label="Test" :loading="probing" :disabled="!url.trim()" />
      </div>
    </UFormField>

    <UFormField label="Name (optional)" :ui="{ label: 'label mb-1.5' }">
      <UInput v-model="name" :maxlength="64" placeholder="Family relay" class="w-full" />
    </UFormField>

    <UFormField :ui="{ label: 'label mb-1.5 flex w-full items-center justify-between' }">
      <template #label>
        <span>Access token <span class="text-dimmed">(optional)</span></span>
        <span v-if="token.trim()" class="font-mono text-[9px] tracking-[0.12em] text-warning">PRIVATE GROUP</span>
      </template>
      <UInput
        v-model="token"
        :type="showToken ? 'text' : 'password'"
        autocomplete="off"
        icon="i-lucide-lock"
        placeholder="Leave blank for an open relay"
        class="w-full"
        :ui="{ base: 'font-mono text-[13px]', trailing: 'pe-1' }"
      >
        <template #trailing>
          <UButton
            size="xs"
            variant="link"
            color="neutral"
            :label="showToken ? 'Hide' : 'Show'"
            :aria-pressed="showToken"
            @click="showToken = !showToken"
          />
        </template>
      </UInput>
      <p class="mt-1.5 text-[12px] text-muted">
        <template v-if="editing?.hasToken">Saved tokens can't be shown: enter it again, or leave blank to remove it.</template>
        <template v-else>Leave blank for an open relay. Use a token for a closed family or team relay.</template>
      </p>
    </UFormField>

    <LcdReadout v-if="checks.length" :bezel="false" class="space-y-1.5 px-3 py-2.5 text-[10px] font-bold tracking-[0.12em]" role="status">
      <p v-for="check in checks" :key="check.label" class="flex items-center gap-2">
        <StatusLed :color="check.ok ? 'success' : 'error'" size="sm" />
        <span class="uppercase">{{ check.label }}</span>
        <span class="truncate text-lcd-dim">{{ check.detail }}</span>
      </p>
    </LcdReadout>

    <div v-else-if="failure" role="alert">
      <LcdReadout :bezel="false" class="flex items-center gap-2 px-3 py-2.5 text-[10px] font-bold tracking-[0.12em]">
        <StatusLed color="error" size="sm" />
        <span class="uppercase">{{ failure.title }}</span>
        <span class="truncate text-lcd-dim">{{ failure.detail }}</span>
      </LcdReadout>
      <p class="mt-2 text-[12px] text-muted">{{ failure.help }}</p>
      <p v-if="result?.errorMessage" class="mt-1 font-mono text-[11px] break-words text-dimmed">{{ result.errorMessage }}</p>
      <UButton
        v-if="result?.errorKind === 'access_denied' && nodeId"
        size="sm"
        color="neutral"
        class="mt-2"
        :icon="nodeIdCopied ? 'i-lucide-check' : 'i-lucide-copy'"
        :label="nodeIdCopied ? 'Copied' : 'Copy Node ID'"
        @click="copyNodeId(nodeId)"
      />
    </div>

    <p v-if="isPrivate" class="flex items-start gap-2 text-[12px] text-muted">
      <StatusLed color="warning" size="sm" class="mt-[5px]" />
      <span><b class="text-default">Private relay:</b> it gates every caller, so contacts without its token or allowlist can't dial you first. Share the relay QR with everyone in your group.</span>
    </p>

    <UAlert v-if="error" color="error" variant="subtle" icon="i-lucide-triangle-alert" :description="error" />

    <div class="flex gap-2">
      <span class="flex-1" />
      <UButton size="sm" color="neutral" label="Cancel" @click="emit('cancel')" />
      <UButton
        size="sm"
        variant="solid"
        :label="editing ? 'Save' : 'Save & use relay'"
        :loading="saving"
        :disabled="!result?.ok || saving"
        @click="save"
      />
    </div>
  </form>
</template>
