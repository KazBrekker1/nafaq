<script setup lang="ts">
import { invoke } from "@tauri-apps/api/core";
import type { AppSettings } from "~/composables/useSettings";
import type { SettingSelectOption } from "~/components/SettingSelect.vue";
import { relayStatusColor } from "~/utils/format";

const { public: { appVersion } } = useRuntimeConfig();
const { displayName, relayStatus, nodeError, shareTicket } = useCall();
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

// ── Identity security ─────────────────────────────────────
const storageLabel = computed(() => {
  switch (storageBackend.value) {
    case "os_keychain": return "OS Keychain";
    case "private_file": return "Private App Storage";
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
  { key: "preferredMic", label: "MICROPHONE", options: deviceOptions("audioinput", "Microphone"), placeholder: "— Default —", apply: v => media.switchMic(v) },
  { key: "preferredCamera", label: "CAMERA", options: deviceOptions("videoinput", "Camera"), placeholder: "— Default —", apply: v => media.switchCamera(v) },
  ...(canPickSpeaker
    ? [{ key: "preferredSpeaker", label: "SPEAKER", options: deviceOptions("audiooutput", "Speaker"), placeholder: "— Default —" } satisfies SelectField]
    : []),
]);

// ── Call Quality ─────────────────────────────────────────
const qualityField: SelectField = {
  key: "videoQuality",
  label: "VIDEO QUALITY",
  options: [
    { value: "auto", label: "AUTO" },
    { value: "low", label: "LOW" },
    { value: "medium", label: "MEDIUM" },
    { value: "high", label: "HIGH" },
  ],
};

async function onSelect(field: SelectField, value: string) {
  if (await save({ [field.key]: value || null } as Partial<AppSettings>)) field.apply?.(value);
}

onMounted(loadDevices);
</script>

<template>
  <div class="min-h-full bg-default pb-4">
    <!-- Header -->
    <div class="border-b-2 border-(--ui-border-accented) px-6 py-4 sticky top-0 bg-default z-10">
      <h1 class="text-sm font-black uppercase tracking-[4px] text-highlighted">Settings</h1>
    </div>

    <div class="max-w-xl mx-auto">

      <!-- ── IDENTITY ── -->
      <section class="border-b-2 border-(--ui-border-accented)">
        <div class="px-6 sm:px-8 py-4 border-b border-muted">
          <p class="label">IDENTITY</p>
        </div>

        <!-- Display Name -->
        <div class="px-6 sm:px-8 py-5 border-b border-muted">
          <p class="label mb-2">DISPLAY NAME</p>
          <NameInput v-model="displayName" />
        </div>

        <!-- Node ID -->
        <div class="px-6 sm:px-8 py-5 border-b border-muted">
          <p class="label mb-2">NODE ID</p>
          <IdentityCard :show-name="false" />
        </div>

        <!-- Relay Runtime -->
        <div class="px-6 sm:px-8 py-5 border-b border-muted">
          <div class="flex items-center justify-between gap-5 mb-2">
            <div>
              <p class="label mb-1">RELAY STATUS</p>
              <p class="text-xs text-muted">Tickets are available when the project relay is online.</p>
            </div>
            <UBadge :color="relayStatusColor(relayStatus)" class="shrink-0">
              {{ relayStatus.toUpperCase() }}
            </UBadge>
          </div>
          <p class="text-[10px] text-muted">
            {{ shareTicket ? "Share ticket ready" : "Share ticket unavailable until relay is online" }}
          </p>
          <p v-if="nodeError" class="text-[10px] text-error mt-1">
            {{ nodeError }}
          </p>
          <UButton
            v-if="relayTrouble"
            class="mt-3"
            size="xs"
            variant="subtle"
            color="warning"
            icon="i-heroicons-arrow-path"
            label="Retry relay"
            :loading="relayRetrying"
            @click="onRetryRelay"
          />
        </div>

        <!-- Identity Security -->
        <div class="px-6 sm:px-8 py-5 space-y-4">
          <div class="flex items-center justify-between gap-5">
            <div>
              <p class="label mb-1">IDENTITY SECURITY</p>
              <p class="text-xs text-muted">Your node ID stays the same across restarts. Back it up to move it to another device or recover it.</p>
            </div>
            <UBadge color="primary" variant="subtle" class="shrink-0">{{ storageLabel.toUpperCase() }}</UBadge>
          </div>

          <div class="flex flex-wrap gap-2">
            <UButton size="sm" icon="i-heroicons-lock-closed" :variant="identityPanel === 'export' ? 'solid' : 'subtle'" label="Export backup" @click="openIdentityPanel('export')" />
            <UButton size="sm" icon="i-heroicons-arrow-down-tray" color="neutral" :variant="identityPanel === 'import' ? 'solid' : 'subtle'" label="Import backup" @click="openIdentityPanel('import')" />
            <UButton size="sm" icon="i-heroicons-arrow-path" color="error" :variant="identityPanel === 'reset' ? 'solid' : 'subtle'" label="Reset identity" @click="openIdentityPanel('reset')" />
          </div>

          <!-- Export -->
          <form v-if="identityPanel === 'export'" class="space-y-3 border-2 border-default p-4" @submit.prevent="onExport">
            <template v-if="!exportedBackup">
              <p class="text-[10px] text-muted">The backup is encrypted with this passphrase. Without it the backup can't be restored. There is no reset.</p>
              <UInput v-model="exportPassphrase" type="password" autocomplete="new-password" :placeholder="`Passphrase (at least ${MIN_PASSPHRASE} characters)`" class="w-full" />
              <UInput v-model="exportConfirm" type="password" autocomplete="new-password" placeholder="Repeat passphrase" class="w-full" />
              <p v-if="exportConfirm && exportPassphrase !== exportConfirm" class="text-[10px] text-error">Passphrases don't match.</p>
              <UButton type="submit" block label="Create encrypted backup" :loading="identityBusy" :disabled="!exportValid || identityBusy" />
            </template>
            <template v-else>
              <p class="label">YOUR BACKUP</p>
              <p class="select-text break-all border-2 border-primary bg-elevated p-2 font-mono text-[10px] text-highlighted">{{ exportedBackup }}</p>
              <UButton
                block
                :icon="backupCopied ? 'i-heroicons-check' : 'i-heroicons-clipboard-document'"
                :label="backupCopied ? 'Copied' : 'Copy backup'"
                @click="copyBackup(exportedBackup)"
              />
              <p class="text-[10px] text-muted">Keep it somewhere safe, away from the passphrase.</p>
            </template>
          </form>

          <!-- Import -->
          <form v-else-if="identityPanel === 'import'" class="space-y-3 border-2 border-default p-4" @submit.prevent="onImport">
            <p class="text-[10px] text-warning">This replaces the identity on this device. Back up the current one first if you may need it again.</p>
            <UTextarea v-model="importBackup" :rows="3" autoresize placeholder="nafaq-id-v1:..." class="w-full font-mono" />
            <UInput v-model="importPassphrase" type="password" autocomplete="current-password" placeholder="Backup passphrase" class="w-full" />
            <UButton type="submit" block label="Restore this identity" :loading="identityBusy" :disabled="!importValid || identityBusy" />
          </form>

          <!-- Reset -->
          <form v-else-if="identityPanel === 'reset'" class="space-y-3 border-2 border-error/60 p-4" @submit.prevent="onReset">
            <p class="text-[10px] text-error">This creates a brand-new node ID. Contacts will need to add you again. The current identity can only come back from a backup.</p>
            <UInput v-model="resetConfirm" placeholder="Type RESET to confirm" class="w-full" />
            <UButton type="submit" color="error" block label="Reset identity" :loading="identityBusy" :disabled="!resetValid || identityBusy" />
          </form>

          <UAlert v-if="identityError" color="error" variant="subtle" icon="i-heroicons-exclamation-triangle" :description="identityError" />
        </div>
      </section>

      <!-- ── DEVICES ── -->
      <section class="border-b-2 border-(--ui-border-accented)">
        <div class="px-6 sm:px-8 py-4 border-b border-muted">
          <p class="label">DEVICES</p>
        </div>

        <SettingSelect
          v-for="(field, idx) in deviceFields"
          :key="field.key"
          class="px-6 sm:px-8 py-5"
          :class="{ 'border-b border-muted': idx < deviceFields.length - 1 }"
          :label="field.label"
          :options="field.options"
          :placeholder="field.placeholder"
          :model-value="settings[field.key] ?? ''"
          @update:model-value="onSelect(field, $event)"
        />
      </section>

      <!-- ── CALL QUALITY ── -->
      <section class="border-b-2 border-(--ui-border-accented)">
        <div class="px-6 sm:px-8 py-4 border-b border-muted">
          <p class="label">CALL QUALITY</p>
        </div>

        <!-- Video Quality: segmented control. Pressing the active item would
             deselect it, so only non-empty values are saved. -->
        <div class="px-6 sm:px-8 py-5 border-b border-muted">
          <p id="video-quality-label" class="label mb-2">{{ qualityField.label }}</p>
          <UToggleGroup
            :model-value="settings.videoQuality"
            :items="qualityField.options"
            attached
            variant="subtle"
            active-variant="solid"
            aria-labelledby="video-quality-label"
            class="flex w-full"
            :ui="{ item: 'flex-1 justify-center' }"
            @update:model-value="(value) => typeof value === 'string' && value && onSelect(qualityField, value)"
          />
        </div>

        <!-- Data Saver -->
        <div class="px-6 sm:px-8 py-5">
          <div class="flex items-center justify-between gap-5">
            <div>
              <p class="label mb-1">DATA SAVER</p>
              <p class="text-xs text-muted">Lower resolution, less bandwidth</p>
            </div>
            <USwitch
              :model-value="settings.dataSaver"
              class="shrink-0"
              @update:model-value="(val) => save({ dataSaver: val })"
            />
          </div>
        </div>
      </section>

      <!-- ── ABOUT ── -->
      <section class="border-b-2 border-(--ui-border-accented)">
        <div class="px-6 sm:px-8 py-4 border-b border-muted">
          <p class="label">ABOUT</p>
        </div>
        <div class="px-6 sm:px-8 py-5 space-y-4">
          <div class="flex items-center justify-between">
            <p class="label">VERSION</p>
            <p class="text-xs text-default">{{ appVersion }}</p>
          </div>
          <div class="flex items-center justify-between">
            <p class="label">TRANSPORT</p>
            <p class="text-xs text-default">{{ irohVersion ? `Iroh ${irohVersion}` : "Iroh" }}</p>
          </div>
          <div class="flex items-center justify-between gap-3">
            <div>
              <p class="label">DIAGNOSTIC LOG</p>
              <p class="text-[10px] text-muted">Recent connection and media events for bug reports. Includes node IDs, never message text or media.</p>
            </div>
            <UButton
              size="xs"
              variant="subtle"
              :icon="logCopied ? 'i-heroicons-check' : 'i-heroicons-clipboard-document'"
              :label="logCopied ? 'Copied' : 'Copy log'"
              @click="onCopyDiagnosticLog"
            />
          </div>
          <div class="space-y-2">
            <div class="flex items-center justify-between gap-3">
              <p class="label">UPDATES</p>
              <UButton
                size="xs"
                variant="subtle"
                icon="i-heroicons-arrow-path"
                :label="updateButtonLabel"
                :loading="updateStatus === 'checking'"
                @click="hasUpdate ? (updateModalOpen = true) : onCheckUpdates()"
              />
            </div>
            <p
              v-if="updateLine"
              class="text-[10px]"
              :class="updateStatus === 'error' ? (updateErrorKind === 'permission' ? 'text-warning' : 'text-error') : 'text-muted'"
            >
              {{ updateLine }}
            </p>
          </div>
        </div>
      </section>

    </div>

    <AppUpdateModal v-model:open="updateModalOpen" />
  </div>
</template>
