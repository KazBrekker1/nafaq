<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue";
import { useTimeoutFn } from "@vueuse/core";
import { useRelayConfig, RELAY_SETUP_PREFIX, type ParsedRelaySetup, type RelayPreset } from "~/composables/useRelayConfig";
import { relayHost, truncateNodeId } from "~/utils/format";
import { relayMarkState } from "~/utils/nafaqMark";

// Settings → Relay: live status, saved presets (the Nafaq relay is always
// one tap away), add/test/edit, share and scan relay setup QRs.
const { nodeId, relayStatus, nodeError, relayUrl, isCustomRelay, relayRttMs, retryRelay } = useNodeRuntime();
const { config, refresh, deletePreset, parseSetupUri } = useRelayConfig();
const { add: addContact, isContact } = useContacts();
const toast = useToast();
const route = useRoute();
const router = useRouter();

onMounted(() => void refresh().catch(e => console.warn("[relay] get_relay_config failed:", e)));
watch(relayUrl, () => void refresh().catch(() => {}));

// ── Status ────────────────────────────────────────────────
const trouble = computed(() => relayStatus.value === "degraded" || relayStatus.value === "offline");
const relayMark = computed(() => relayMarkState(relayStatus.value, !!nodeId.value));
const retrying = ref(false);
async function onRetry() {
  retrying.value = true;
  try {
    await retryRelay();
  } catch (e) {
    toast.add({ title: "Relay retry failed", description: String(e), color: "error" });
  } finally {
    retrying.value = false;
  }
}

// ── Presets ───────────────────────────────────────────────
const presets = computed(() => config.value?.presets ?? []);
const activeId = computed(() => config.value?.activeId);

function access(preset: RelayPreset) {
  if (preset.isDefault) return "open";
  return preset.hasToken ? "private group" : "custom";
}

// Targets outlive their modal's close animation.
const switchTarget = ref<RelayPreset | null>(null);
const switchOpen = ref(false);
function askSwitch(preset: RelayPreset) {
  switchTarget.value = preset;
  switchOpen.value = true;
}

const shareTarget = ref<RelayPreset | null>(null);
const shareOpen = ref(false);
function share(preset: RelayPreset) {
  shareTarget.value = preset;
  shareOpen.value = true;
}

// Delete is two-step: arm, then press again within a few seconds.
const confirmingDelete = ref<string | null>(null);
const { start: startDisarm, stop: stopDisarm } = useTimeoutFn(() => {
  confirmingDelete.value = null;
}, 3000, { immediate: false });

async function onDelete(preset: RelayPreset) {
  if (confirmingDelete.value !== preset.id) {
    confirmingDelete.value = preset.id;
    startDisarm();
    return;
  }
  stopDisarm();
  confirmingDelete.value = null;
  try {
    await deletePreset(preset.id);
  } catch (e) {
    toast.add({ title: "Couldn't delete relay", description: String(e), color: "error" });
  }
}

// ── Add / edit ────────────────────────────────────────────
interface EditorState {
  key: number;
  editing: RelayPreset | null;
  prefill: { url: string; name?: string | null; authToken?: string | null } | null;
}
const editor = ref<EditorState | null>(null);
let editorKey = 0;

function openEditor(editing: RelayPreset | null = null, prefill: EditorState["prefill"] = null) {
  editor.value = { key: ++editorKey, editing, prefill };
}

function onSaved(preset: RelayPreset) {
  const wasEditing = !!editor.value?.editing;
  editor.value = null;
  if (wasEditing) toast.add({ title: "Relay saved", description: relayHost(preset.url), color: "success" });
  else askSwitch(preset);
}

// ── Scan / import relay setup ─────────────────────────────
const scannerOpen = ref(false);
const bundledContact = ref<{ nodeId: string; name: string; relayUrl: string } | null>(null);

async function importSetup(raw: string) {
  let setup: ParsedRelaySetup;
  try {
    setup = await parseSetupUri(raw);
  } catch (e) {
    toast.add({ title: "Not a relay setup QR", description: String(e), color: "error" });
    return;
  }
  openEditor(null, { url: setup.url, name: setup.name, authToken: setup.authToken });
  bundledContact.value = setup.contactNodeId && setup.contactNodeId !== nodeId.value && !isContact(setup.contactNodeId)
    ? { nodeId: setup.contactNodeId, name: setup.contactName || truncateNodeId(setup.contactNodeId), relayUrl: setup.url }
    : null;
}

async function addBundledContact() {
  const contact = bundledContact.value;
  if (!contact) return;
  try {
    await addContact({
      node_id: contact.nodeId,
      display_name: contact.name,
      added_at: Date.now(),
      last_seen: 0,
      source: "manual",
      relay_url: contact.relayUrl,
    });
    toast.add({ title: `Added ${contact.name}`, color: "success" });
    bundledContact.value = null;
  } catch (e) {
    toast.add({ title: "Couldn't add contact", description: String(e), color: "error" });
  }
}

// Add Contact hands a pasted relay setup link over as ?relaySetup=…
onMounted(() => {
  const setup = route.query.relaySetup;
  if (typeof setup === "string" && setup.startsWith(RELAY_SETUP_PREFIX)) {
    void router.replace({ query: {} });
    void importSetup(setup);
  }
});
</script>

<template>
  <PanelSection :index="2" label="Relay" :meta="isCustomRelay ? 'Own relay' : 'Nafaq relay'">
    <div class="divide-y divide-seam-soft border-b border-seam-soft md:border-b-0">
      <!-- Status -->
      <div class="px-4 pt-2 pb-3.5">
        <LcdReadout :bezel="false" class="flex min-h-[40px] items-center gap-2 px-3 py-1.5 text-[10px] font-bold tracking-[0.16em]">
          <NafaqMark :state="relayMark" :size="20" decorative instant-on-mount />
          <span class="shrink-0 uppercase" role="status">{{ relayStatus }}</span>
          <span class="truncate text-lcd-dim">{{ relayHost(relayUrl) }}</span>
          <span class="flex-1" />
          <UButton
            v-if="trouble"
            size="xs"
            color="neutral"
            icon="i-lucide-refresh-cw"
            label="Retry"
            class="h-[26px]"
            :loading="retrying"
            @click="onRetry"
          />
          <span v-else-if="relayStatus === 'online' && relayRttMs != null" class="shrink-0">{{ relayRttMs }}<small class="text-lcd-dim"> MS</small></span>
        </LcdReadout>
        <p v-if="nodeError" class="mt-2 text-[12px] text-error" role="alert">{{ nodeError }}</p>
      </div>

      <!-- Saved relays -->
      <div class="space-y-3 px-4 py-3.5">
        <ul class="divide-y divide-seam-soft overflow-hidden rounded-[5px] border border-seam" aria-label="Saved relays">
          <li
            v-for="preset in presets"
            :key="preset.id"
            class="flex min-h-[56px] items-center gap-3 px-3 py-2.5"
            :class="preset.id === activeId ? 'bg-(--nf-row-selected) shadow-[inset_3px_0_0_var(--ui-color-primary-400)]' : ''"
          >
            <StatusLed :color="preset.id === activeId ? (trouble ? 'warning' : 'success') : 'off'" />
            <div class="min-w-0 flex-1">
              <p class="flex items-center gap-2 truncate text-[14px] font-bold text-highlighted">
                <span class="truncate">{{ preset.isDefault ? "Nafaq relay" : preset.name }}</span>
                <span v-if="preset.isDefault" class="font-mono text-[9px] tracking-[0.12em] text-primary">DEFAULT</span>
                <span v-else-if="preset.hasToken" class="font-mono text-[9px] tracking-[0.12em] text-dimmed">TOKEN</span>
              </p>
              <p class="mt-0.5 truncate font-mono text-[11px] text-dimmed">{{ relayHost(preset.url) }} · {{ access(preset) }}</p>
            </div>
            <div class="flex shrink-0 items-center gap-1.5">
              <template v-if="!preset.isDefault">
                <UButton size="sm" color="neutral" icon="i-lucide-qr-code" :aria-label="`Share ${preset.name} setup QR`" @click="share(preset)" />
                <UButton size="sm" color="neutral" icon="i-lucide-pencil" :aria-label="`Edit ${preset.name}`" @click="openEditor(preset)" />
                <UButton
                  v-if="preset.id !== activeId"
                  size="sm"
                  color="error"
                  :variant="confirmingDelete === preset.id ? 'solid' : 'subtle'"
                  icon="i-lucide-trash-2"
                  :aria-label="confirmingDelete === preset.id ? `Confirm delete ${preset.name}` : `Delete ${preset.name}`"
                  @click="onDelete(preset)"
                />
              </template>
              <span v-if="preset.id === activeId" class="label ps-1 text-primary">Active</span>
              <UButton v-else size="sm" color="neutral" label="Use" @click="askSwitch(preset)" />
            </div>
          </li>
        </ul>

        <div class="flex flex-wrap gap-2">
          <UButton size="sm" color="neutral" icon="i-lucide-plus" label="Add relay" :disabled="!!editor" @click="openEditor()" />
          <UButton size="sm" color="neutral" icon="i-lucide-scan-line" label="Scan relay QR" @click="scannerOpen = true" />
        </div>

        <UAlert
          v-if="bundledContact"
          color="primary"
          variant="subtle"
          icon="i-lucide-user-plus"
          :title="`Add ${bundledContact.name} as a contact?`"
          description="This relay QR also carries their contact address."
          :actions="[
            { label: 'Add contact', color: 'primary', variant: 'solid', onClick: addBundledContact },
            { label: 'Not now', color: 'neutral', variant: 'link', onClick: () => { bundledContact = null } },
          ]"
        />

        <RelayEditor
          v-if="editor"
          :key="editor.key"
          :editing="editor.editing"
          :prefill="editor.prefill"
          :node-id="nodeId"
          @saved="onSaved"
          @cancel="editor = null"
        />

        <p class="text-[12px] text-muted">
          Relays help devices find each other and forward encrypted traffic when a direct path isn't possible. Switching back to the Nafaq relay keeps your saved relays.
        </p>
      </div>
    </div>

    <RelaySwitchModal v-model:open="switchOpen" :preset="switchTarget" />
    <RelayShareModal v-model:open="shareOpen" :preset="shareTarget" />
    <QrScanner v-model:open="scannerOpen" @scan="importSetup" />
  </PanelSection>
</template>
