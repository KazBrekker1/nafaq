<script setup lang="ts">
import { invoke } from "@tauri-apps/api/core";
import type { AppSettings } from "~/composables/useSettings";
import type { SettingSelectOption } from "~/components/SettingSelect.vue";
import { relayMarkState } from "~/utils/nafaqMark";

const { public: { appVersion } } = useRuntimeConfig();
const { displayName, relayStatus, nodeError, shareTicket, nodeId } = useCall();
const {
  irohVersion, storageBackend, retryRelay, exportIdentityBackup, importIdentityBackup, resetIdentity,
} = useNodeRuntime();
const { settings, save: saveSettings } = useSettings();
const toast = useToast();

// ── Relay ─────────────────────────────────────────────────
const relayRetrying = ref(false);
const relayTrouble = computed(() => relayStatus.value === "degraded" || relayStatus.value === "offline");

async function onRetryRelay() {
  relayRetrying.value = true;
  try {
    await retryRelay();
  } catch (e) {
    toast.add({ title: "Relay retry failed", description: String(e), color: "error" });
  } finally {
    relayRetrying.value = false;
  }
}

// The strip's mark carries the relay state; the words beside it say the same.
const relayMark = computed(() => relayMarkState(relayStatus.value, !!nodeId.value));

// ── Node ID ───────────────────────────────────────────────
const qrModalOpen = ref(false);
const { copy: copyNodeIdText, copied: nodeIdCopied } = useClipboard();
function copyNodeId() {
  if (nodeId.value) copyNodeIdText(nodeId.value);
}

// ── Identity security ─────────────────────────────────────
const storageLabel = computed(() => {
  switch (storageBackend.value) {
    case "os_keychain": return "Keychain";
    case "private_file": return "App storage";
    case null: return "—";
    default: return storageBackend.value;
  }
});

const MIN_PASSPHRASE = 8;
const identityPanel = ref<"none" | "export" | "import" | "reset">("none");
const exportPassphrase = ref("");
const exportConfirm = ref("");
const exportedBackup = ref<string | null>(null);
const importBackup = ref("");
const importPassphrase = ref("");
const resetConfirm = ref("");
const identityBusy = ref(false);
const identityError = ref<string | null>(null);
const { copy: copyBackup, copied: backupCopied } = useClipboard({ copiedDuring: 2000 });

// ── Diagnostics ───────────────────────────────────────────
const { copy: copyLog, copied: logCopied } = useClipboard({ copiedDuring: 2000 });
async function onCopyDiagnosticLog() {
  try {
    const log = await invoke<string>("read_diagnostic_log");
    await copyLog(`Nafaq ${appVersion}\n${log}`);
  } catch (e) {
    toast.add({ title: "Couldn't copy the log", description: String(e), color: "error" });
  }
}

const exportValid = computed(() =>
  exportPassphrase.value.length >= MIN_PASSPHRASE && exportPassphrase.value === exportConfirm.value);
const importValid = computed(() =>
  importBackup.value.trim().startsWith("nafaq-id-v1:") && importPassphrase.value.length > 0);
const resetValid = computed(() => resetConfirm.value.trim().toUpperCase() === "RESET");

function openIdentityPanel(panel: typeof identityPanel.value) {
  identityPanel.value = identityPanel.value === panel ? "none" : panel;
  identityError.value = null;
  exportedBackup.value = null;
  exportPassphrase.value = "";
  exportConfirm.value = "";
  importBackup.value = "";
  importPassphrase.value = "";
  resetConfirm.value = "";
}

async function runIdentityAction(action: () => Promise<void>) {
  if (identityBusy.value) return;
  identityBusy.value = true;
  identityError.value = null;
  try {
    await action();
  } catch (e) {
    identityError.value = String(e);
  } finally {
    identityBusy.value = false;
  }
}

function onExport() {
  if (!exportValid.value) return;
  void runIdentityAction(async () => {
    exportedBackup.value = await exportIdentityBackup(exportPassphrase.value);
    exportPassphrase.value = "";
    exportConfirm.value = "";
  });
}

function onImport() {
  if (!importValid.value) return;
  // Decrypting (Argon2) and restarting the node takes a moment: show progress
  // in a toast; a failure is reported inline in the panel by runIdentityAction.
  void runIdentityAction(async () => {
    await toast.promise(importIdentityBackup(importBackup.value, importPassphrase.value), {
      loading: "Restoring identity…",
      success: { title: "Identity restored from backup", color: "success" },
    });
    openIdentityPanel("none");
  });
}

function onReset() {
  if (!resetValid.value) return;
  void runIdentityAction(async () => {
    await toast.promise(resetIdentity(), {
      loading: "Creating new identity…",
      success: { title: "New identity created", color: "success" },
    });
    openIdentityPanel("none");
  });
}

// ── Updates ───────────────────────────────────────────────
const {
  status: updateStatus, latestVersion, errorMessage: updateError, errorKind: updateErrorKind, updatePlatform,
  downloadProgress, progressKnown, hasUpdate, checkForUpdate,
} = useAppUpdate();
const updateModalOpen = ref(false);

const updateLine = computed(() => {
  switch (updateStatus.value) {
    case "checking": return "Checking…";
    case "available": return `v${latestVersion.value} is available`;
    case "downloading": return progressKnown.value ? `Downloading update… ${downloadProgress.value}%` : "Downloading update…";
    case "installing": return "Installing…";
    case "ready": return `v${latestVersion.value} is downloaded. Tap Install to finish`;
    case "uptodate": return "You're on the latest version";
    case "unsupported":
      return updatePlatform.value === "ios"
        ? "Updates come from the App Store on this device"
        : "In-app updates are available in the desktop and Android apps";
    case "error":
      if (updateErrorKind.value === "check") return `Check failed: ${updateError.value ?? "unknown error"}`;
      return updateError.value ?? "Update failed";
    default: return "";
  }
});

const updateButtonLabel = computed(() => {
  if (!hasUpdate.value) return "Check for updates";
  if (updateStatus.value === "downloading" || updateStatus.value === "installing") return "Show progress";
  return updateStatus.value === "ready" ? "Install" : "Install update";
});

async function onCheckUpdates() {
  await checkForUpdate();
  if (hasUpdate.value) updateModalOpen.value = true;
}

async function save(patch: Partial<AppSettings>): Promise<boolean> {
  const ok = await saveSettings(patch);
  if (!ok) toast.add({ title: "Could not save setting", color: "error" });
  return ok;
}

// ── Devices ───────────────────────────────────────────────
const media = useMedia();
const allDevices = ref<MediaDeviceInfo[]>([]);

async function enumerate(): Promise<MediaDeviceInfo[]> {
  try {
    return await navigator.mediaDevices.enumerateDevices();
  } catch {
    return [];
  }
}

async function loadDevices() {
  if (!navigator.mediaDevices?.enumerateDevices) {
    allDevices.value = [];
    return;
  }
  let devices = await enumerate();
  // Browsers hide labels until media permission is granted. Only then ask —
  // for just the device kinds that exist — and release the tracks straight
  // away so the camera LED doesn't stay on.
  if (devices.length > 0 && devices.every(d => !d.label)) {
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: devices.some(d => d.kind === "audioinput"),
      video: devices.some(d => d.kind === "videoinput"),
    }).catch(() => null);
    if (stream) {
      stream.getTracks().forEach(t => t.stop());
      devices = await enumerate();
    }
  }
  allDevices.value = devices;
}

function deviceOptions(kind: MediaDeviceKind, fallback: string): SettingSelectOption[] {
  return allDevices.value.filter(d => d.kind === kind).map(d => ({
    value: d.deviceId,
    label: d.label || `${fallback} ${d.deviceId.slice(0, 8)}`,
  }));
}

type SelectKey = "preferredMic" | "preferredCamera" | "preferredSpeaker" | "videoQuality";

interface SelectField {
  key: SelectKey;
  label: string;
  icon?: string;
  options: SettingSelectOption[];
  placeholder?: string;
  // Applies the choice to live media; "" means the system default.
  apply?: (value: string) => void;
}

// Choosing an output device needs setSinkId (missing in WebKit/Android
// WebViews); without it the choice would silently do nothing.
const canPickSpeaker = typeof window !== "undefined" && (
  "setSinkId" in (globalThis.AudioContext?.prototype ?? {})
  || "setSinkId" in (globalThis.HTMLMediaElement?.prototype ?? {})
);

const deviceFields = computed<SelectField[]>(() => [
  { key: "preferredMic", label: "Microphone", icon: "i-lucide-mic", options: deviceOptions("audioinput", "Microphone"), placeholder: "— Default —", apply: v => media.switchMic(v) },
  { key: "preferredCamera", label: "Camera", icon: "i-lucide-video", options: deviceOptions("videoinput", "Camera"), placeholder: "— Default —", apply: v => media.switchCamera(v) },
  ...(canPickSpeaker
    ? [{ key: "preferredSpeaker", label: "Speaker", icon: "i-lucide-volume-2", options: deviceOptions("audiooutput", "Speaker"), placeholder: "— Default —" } satisfies SelectField]
    : []),
]);

// ── Call Quality ─────────────────────────────────────────
const qualityField: SelectField = {
  key: "videoQuality",
  label: "Video quality",
  options: [
    { value: "auto", label: "Auto" },
    { value: "low", label: "Low" },
    { value: "medium", label: "Med" },
    { value: "high", label: "High" },
  ],
};

async function onSelect(field: SelectField, value: string) {
  if (await save({ [field.key]: value || null } as Partial<AppSettings>)) field.apply?.(value);
}

onMounted(loadDevices);

// Desktop: each section becomes a framed module card.
const MODULE = "md:overflow-hidden md:rounded-[6px] md:border md:border-seam md:bg-panel md:pt-3";
</script>

<template>
  <!-- Phones: flat sections in one column. Desktop: module cards in a 680px
       column, then two columns once the pane is 896px wide (a container
       query on the pane): Identity on the left, the rest on the right. -->
  <div class="@container mx-auto min-h-full max-w-2xl bg-default pb-6 md:max-w-none md:bg-chassis md:pb-8">
    <PaneHeader index="04" label="Settings" />

    <div
      class="md:mx-auto md:max-w-[680px] md:px-6 md:pt-5 @min-[896px]:grid @min-[896px]:max-w-[1240px] @min-[896px]:grid-cols-2 @min-[896px]:items-start @min-[896px]:gap-5"
    >
      <div class="md:flex md:flex-col md:gap-4">

        <!-- ── 01 IDENTITY ── -->
        <PanelSection :index="1" label="Identity" :meta="storageLabel" class="pt-4" :class="MODULE" header-class="px-4 mb-1">
          <div class="divide-y divide-seam-soft border-b border-seam-soft md:border-b-0">

            <!-- Display name -->
            <div class="px-4 pt-2 pb-3.5">
              <p class="label mb-2">Display name</p>
              <NameInput v-model="displayName" />
            </div>

            <!-- Node ID -->
            <div class="px-4 py-3.5">
              <div class="mb-2.5 flex items-center justify-between gap-2.5">
                <p class="label">Node ID</p>
                <div class="flex gap-1.5">
                  <UButton size="sm" color="neutral" icon="i-lucide-qr-code" label="QR" :disabled="!nodeId" @click="() => { qrModalOpen = true }" />
                  <UButton
                    size="sm"
                    :color="nodeIdCopied ? 'primary' : 'neutral'"
                    :icon="nodeIdCopied ? 'i-lucide-check' : 'i-lucide-copy'"
                    :label="nodeIdCopied ? 'Copied' : 'Copy'"
                    :aria-label="nodeIdCopied ? 'Node ID copied' : 'Copy node ID'"
                    :disabled="!nodeId"
                    @click="copyNodeId"
                  />
                </div>
              </div>
              <NodeIdHex :node-id="nodeId" />
            </div>

            <!-- Relay -->
            <div class="px-4 py-3.5">
              <p class="label mb-1">Relay</p>
              <p class="mb-2.5 text-[12px] text-muted">Tickets are available when the project relay is online.</p>
              <LcdReadout :bezel="false" class="flex min-h-[40px] items-center gap-2 px-3 py-1.5 text-[10px] font-bold tracking-[0.16em]">
                <NafaqMark :state="relayMark" :size="20" decorative instant-on-mount />
                <span class="uppercase">Relay {{ relayStatus }}</span>
                <span class="flex-1" />
                <span v-if="!relayTrouble" class="text-lcd-dim">{{ shareTicket ? "TICKET READY" : "NO TICKET" }}</span>
                <UButton
                  v-else
                  size="xs"
                  color="neutral"
                  icon="i-lucide-refresh-cw"
                  label="Retry"
                  class="h-[26px]"
                  :loading="relayRetrying"
                  @click="onRetryRelay"
                />
              </LcdReadout>
              <p v-if="!shareTicket" class="mt-2 text-[12px] text-muted">Share ticket unavailable until the relay is online.</p>
              <p v-if="nodeError" class="mt-2 text-[12px] text-error" role="alert">{{ nodeError }}</p>
            </div>

            <!-- Identity security -->
            <div class="space-y-3 px-4 py-3.5">
              <div>
                <p class="label mb-1">Identity backup</p>
                <p class="text-[12px] text-muted">Your node ID stays the same across restarts. Back it up to move it to another device or recover it.</p>
              </div>

              <div class="flex gap-1.5">
                <UButton
                  size="sm"
                  color="neutral"
                  icon="i-lucide-lock"
                  label="Export"
                  class="flex-1 justify-center"
                  :aria-pressed="identityPanel === 'export'"
                  aria-label="Export backup"
                  @click="openIdentityPanel('export')"
                />
                <UButton
                  size="sm"
                  color="neutral"
                  icon="i-lucide-download"
                  label="Import"
                  class="flex-1 justify-center"
                  :aria-pressed="identityPanel === 'import'"
                  aria-label="Import backup"
                  @click="openIdentityPanel('import')"
                />
                <UButton
                  size="sm"
                  color="error"
                  label="Reset"
                  class="flex-1 justify-center"
                  :aria-pressed="identityPanel === 'reset'"
                  aria-label="Reset identity"
                  @click="openIdentityPanel('reset')"
                />
              </div>

              <!-- Export -->
              <form v-if="identityPanel === 'export'" class="space-y-3 rounded-md border border-(--nf-key-border) bg-module p-3.5" @submit.prevent="onExport">
                <template v-if="!exportedBackup">
                  <p class="text-[12px] text-muted">The backup is encrypted with this passphrase. Without it the backup can't be restored. There is no reset.</p>
                  <UInput v-model="exportPassphrase" type="password" autocomplete="new-password" :placeholder="`Passphrase (at least ${MIN_PASSPHRASE} characters)`" aria-label="Passphrase" class="w-full" />
                  <UInput v-model="exportConfirm" type="password" autocomplete="new-password" placeholder="Repeat passphrase" aria-label="Repeat passphrase" class="w-full" />
                  <p v-if="exportConfirm && exportPassphrase !== exportConfirm" class="text-[12px] text-error">Passphrases don't match.</p>
                  <UButton type="submit" variant="solid" block label="Create encrypted backup" :loading="identityBusy" :disabled="!exportValid || identityBusy" />
                </template>
                <template v-else>
                  <p class="label">Your backup</p>
                  <LcdReadout :bezel="false" class="max-h-32 overflow-y-auto p-2.5 text-[10px] break-all select-text">{{ exportedBackup }}</LcdReadout>
                  <UButton
                    block
                    color="neutral"
                    :icon="backupCopied ? 'i-lucide-check' : 'i-lucide-copy'"
                    :label="backupCopied ? 'Copied' : 'Copy backup'"
                    @click="copyBackup(exportedBackup)"
                  />
                  <p class="text-[12px] text-muted">Keep it somewhere safe, away from the passphrase.</p>
                </template>
              </form>

              <!-- Import -->
              <form v-else-if="identityPanel === 'import'" class="space-y-3 rounded-md border border-(--nf-key-border) bg-module p-3.5" @submit.prevent="onImport">
                <p class="text-[12px] text-warning">This replaces the identity on this device. Back up the current one first if you may need it again.</p>
                <UTextarea v-model="importBackup" :rows="3" autoresize placeholder="nafaq-id-v1:..." aria-label="Backup" class="w-full font-mono" />
                <UInput v-model="importPassphrase" type="password" autocomplete="current-password" placeholder="Backup passphrase" aria-label="Backup passphrase" class="w-full" />
                <UButton type="submit" variant="solid" block label="Restore this identity" :loading="identityBusy" :disabled="!importValid || identityBusy" />
              </form>

              <!-- Reset -->
              <form v-else-if="identityPanel === 'reset'" class="space-y-3 rounded-md border border-error/60 bg-module p-3.5" @submit.prevent="onReset">
                <p class="text-[12px] text-error">This creates a brand-new node ID. Contacts will need to add you again. The current identity can only come back from a backup.</p>
                <UInput v-model="resetConfirm" placeholder="Type RESET to confirm" aria-label="Type RESET to confirm" class="w-full" />
                <UButton type="submit" color="error" variant="solid" block label="Reset identity" :loading="identityBusy" :disabled="!resetValid || identityBusy" />
              </form>

              <UAlert v-if="identityError" color="error" variant="subtle" icon="i-lucide-triangle-alert" :description="identityError" />
            </div>
          </div>
        </PanelSection>

      </div>

      <div class="md:mt-4 md:flex md:flex-col md:gap-4 @min-[896px]:mt-0">
        <!-- ── 02 DEVICES ── -->
        <PanelSection :index="2" label="Devices" class="pt-5" :class="MODULE" header-class="px-4 mb-1">
          <div class="divide-y divide-seam-soft border-b border-seam-soft md:border-b-0">
            <SettingSelect
              v-for="field in deviceFields"
              :key="field.key"
              class="px-4 py-3.5"
              :label="field.label"
              :icon="field.icon"
              :options="field.options"
              :placeholder="field.placeholder"
              :model-value="settings[field.key] ?? ''"
              @update:model-value="onSelect(field, $event)"
            />
          </div>
        </PanelSection>

        <!-- ── 03 CALL QUALITY ── -->
        <PanelSection :index="3" label="Call quality" class="pt-5" :class="MODULE" header-class="px-4 mb-1">
          <div class="divide-y divide-seam-soft border-b border-seam-soft md:border-b-0">
            <!-- Video quality: segmented control. Pressing the active item would
                 deselect it, so only non-empty values are saved. -->
            <div class="px-4 pt-2 pb-3.5">
              <p id="video-quality-label" class="label mb-2">{{ qualityField.label }}</p>
              <UToggleGroup
                :model-value="settings.videoQuality"
                :items="qualityField.options"
                color="neutral"
                variant="subtle"
                active-color="primary"
                active-variant="subtle"
                size="sm"
                aria-labelledby="video-quality-label"
                class="flex w-full"
                :ui="{ item: 'h-[38px] flex-1 justify-center rounded-md data-[state=on]:translate-y-px data-[state=on]:bg-well data-[state=on]:shadow-(--nf-key-pressed)' }"
                @update:model-value="(value) => typeof value === 'string' && value && onSelect(qualityField, value)"
              >
                <template #leading="{ pressed }">
                  <StatusLed v-if="pressed" color="primary" size="sm" />
                </template>
              </UToggleGroup>
            </div>

            <!-- Data saver -->
            <div class="flex items-center justify-between gap-4 px-4 py-3.5">
              <div>
                <p id="data-saver-label" class="label mb-1">Data saver</p>
                <p class="text-[12px] text-muted">Lower resolution, less bandwidth</p>
              </div>
              <USwitch
                :model-value="settings.dataSaver"
                aria-labelledby="data-saver-label"
                class="shrink-0"
                @update:model-value="(val) => save({ dataSaver: val })"
              />
            </div>
          </div>
        </PanelSection>

        <!-- ── 04 ABOUT ── -->
        <PanelSection :index="4" label="About" class="pt-5" :class="MODULE" header-class="px-4 mb-1">
          <div class="divide-y divide-seam-soft border-b border-seam-soft md:border-b-0">
            <div class="flex items-center justify-between gap-3 px-4 py-3">
              <p class="label">Version</p>
              <p class="font-mono text-[12px] text-default">{{ appVersion }}</p>
            </div>
            <div class="flex items-center justify-between gap-3 px-4 py-3">
              <p class="label">Transport</p>
              <p class="font-mono text-[12px] text-default">{{ irohVersion ? `Iroh ${irohVersion}` : "Iroh" }}</p>
            </div>
            <div class="flex items-center justify-between gap-3 px-4 py-3.5">
              <div>
                <p class="label mb-1">Diagnostic log</p>
                <p class="text-[12px] text-muted">Recent connection and media events for bug reports. Includes node IDs, never message text or media.</p>
              </div>
              <UButton
                size="sm"
                color="neutral"
                class="shrink-0"
                :icon="logCopied ? 'i-lucide-check' : 'i-lucide-copy'"
                :label="logCopied ? 'Copied' : 'Copy log'"
                @click="onCopyDiagnosticLog"
              />
            </div>
            <div class="space-y-2 px-4 py-3.5">
              <div class="flex items-center justify-between gap-3">
                <p class="label">Updates</p>
                <UButton
                  size="sm"
                  :color="hasUpdate ? 'primary' : 'neutral'"
                  :variant="hasUpdate ? 'solid' : 'subtle'"
                  icon="i-lucide-refresh-cw"
                  :label="updateButtonLabel"
                  :loading="updateStatus === 'checking'"
                  @click="hasUpdate ? (updateModalOpen = true) : onCheckUpdates()"
                />
              </div>
              <p
                v-if="updateLine"
                class="flex items-center gap-2 text-[12px]"
                :class="updateStatus === 'error' ? (updateErrorKind === 'permission' ? 'text-warning' : 'text-error') : 'text-muted'"
              >
                <!-- The bowl fills with the download; the line says the percentage. -->
                <NafaqMark
                  v-if="updateStatus === 'downloading' || updateStatus === 'installing'"
                  :state="updateStatus === 'downloading' && progressKnown ? 'update' : 'loading'"
                  :value="downloadProgress / 100"
                  :size="20"
                  decorative
                />
                <span>{{ updateLine }}</span>
              </p>
            </div>
          </div>
        </PanelSection>
      </div>
    </div>

    <AppUpdateModal v-model:open="updateModalOpen" />
    <NodeIdQrModal v-model:open="qrModalOpen" />
  </div>
</template>
