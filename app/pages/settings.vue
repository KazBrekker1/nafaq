<script setup lang="ts">
import { invoke } from "@tauri-apps/api/core";
import type { AppSettings } from "~/composables/useSettings";
import type { SettingSelectOption } from "~/components/SettingSelect.vue";

const { public: { appVersion } } = useRuntimeConfig();
const { displayName, nodeId } = useCall();
const {
  irohVersion, storageBackend, exportIdentityBackup, importIdentityBackup, resetIdentity,
} = useNodeRuntime();
const { getShareAddress } = useRelayConfig();
const { settings, save: saveSettings } = useSettings();
const toast = useToast();

// ── Node ID ───────────────────────────────────────────────
const qrModalOpen = ref(false);
const { copy: copyNodeIdText, copied: nodeIdCopied } = useClipboard();
async function copyNodeId() {
  if (!nodeId.value) return;
  try {
    const share = await getShareAddress();
    await copyNodeIdText(share.address || nodeId.value);
  } catch {
    await copyNodeIdText(nodeId.value);
  }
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

const deviceFields = computed<SelectField[]>(() => [
  { key: "preferredMic", label: "Microphone", icon: "i-lucide-mic", options: deviceOptions("audioinput", "Microphone"), placeholder: "— Default —", apply: v => media.switchMic(v) },
  { key: "preferredCamera", label: "Camera", icon: "i-lucide-video", options: deviceOptions("videoinput", "Camera"), placeholder: "— Default —", apply: v => media.switchCamera(v) },
  ...(media.canPickSpeaker
    ? [{ key: "preferredSpeaker", label: "Speaker", icon: "i-lucide-volume-2", options: deviceOptions("audiooutput", "Speaker"), placeholder: "— Default —", apply: v => media.switchSpeaker(v) } satisfies SelectField]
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

const themeOptions: SettingSelectOption[] = [
  { value: "system", label: "System" },
  { value: "light", label: "Light" },
  { value: "dark", label: "Dark" },
];

async function onSelect(field: SelectField, value: string) {
  if (await save({ [field.key]: value || null } as Partial<AppSettings>)) field.apply?.(value);
}

onMounted(loadDevices);
if (typeof navigator !== "undefined" && navigator.mediaDevices) {
  useEventListener(navigator.mediaDevices, "devicechange", () => {
    void loadDevices();
  });
}

// ── Background ────────────────────────────────────────────
const os = currentOs();
const isDesktop = isDesktopOs(os);
const android = androidBridge();

type BackgroundKey = "runInBackground" | "launchAtLogin" | "notificationsEnabled";
interface BackgroundToggle { key: BackgroundKey; label: string; description: string }

const backgroundToggles: BackgroundToggle[] = isDesktop
  ? [
      { key: "runInBackground", label: "Keep running in tray", description: `Closing the window hides Nafaq to the ${os === "macos" ? "menu bar" : "system tray"}, so calls and messages still arrive.` },
      { key: "launchAtLogin", label: "Launch at login", description: "Start Nafaq automatically when you sign in." },
      { key: "notificationsEnabled", label: "Notifications", description: "System alerts for incoming calls and messages while Nafaq is hidden or unfocused." },
    ]
  : os === "android"
    ? [
        { key: "runInBackground", label: "Run in background", description: "Keeps Nafaq connected with an ongoing notification, so calls and messages still arrive." },
        { key: "notificationsEnabled", label: "Notifications", description: "Alerts for incoming calls and messages while Nafaq is in the background." },
      ]
    : [];

// Android: the setting drives the foreground service; it only saves once the
// service actually started.
async function onBackgroundToggle(key: BackgroundKey, value: boolean) {
  if (key === "runInBackground" && android) {
    if (value && !android.startBackgroundService()) {
      toast.add({ title: "Couldn't start the background service", color: "error" });
      return;
    }
    if (!value) android.stopBackgroundService();
  }
  if (key === "notificationsEnabled" && value) {
    android?.requestNotificationPermission?.();
  }
  const saved = await save({ [key]: value } as Partial<AppSettings>);
  if (!saved && key === "runInBackground" && android && value) {
    android.stopBackgroundService();
  }
}

// Re-read on return from Android's battery settings.
const batteryUnrestricted = ref(android?.isIgnoringBatteryOptimizations() ?? true);
function refreshBattery() {
  if (android && !document.hidden) batteryUnrestricted.value = android.isIgnoringBatteryOptimizations();
}
useEventListener(window, "focus", refreshBattery);
useEventListener(document, "visibilitychange", refreshBattery);

function onAllowUnrestricted() {
  if (!android?.requestIgnoreBatteryOptimizations()) {
    toast.add({ title: "Couldn't open battery settings", color: "error" });
  }
}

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

        <RelaySettingsSection class="pt-5" :class="MODULE" header-class="px-4 mb-1" />
      </div>

      <div class="md:mt-4 md:flex md:flex-col md:gap-4 @min-[896px]:mt-0">
        <!-- ── 03 DEVICES ── -->
        <PanelSection :index="3" label="Devices" class="pt-5" :class="MODULE" header-class="px-4 mb-1">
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

        <!-- ── 04 CALL QUALITY ── -->
        <PanelSection :index="4" label="Call quality" class="pt-5" :class="MODULE" header-class="px-4 mb-1">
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

        <!-- ── 05 APPEARANCE & SOUND ── -->
        <PanelSection :index="5" label="Appearance & Sound" class="pt-5" :class="MODULE" header-class="px-4 mb-1">
          <div class="divide-y divide-seam-soft border-b border-seam-soft md:border-b-0">
            <div class="px-4 pt-2 pb-3.5">
              <p id="theme-label" class="label mb-2">Theme</p>
              <UToggleGroup
                :model-value="settings.theme"
                :items="themeOptions"
                color="neutral"
                variant="subtle"
                active-color="primary"
                active-variant="subtle"
                size="sm"
                aria-labelledby="theme-label"
                class="flex w-full"
                :ui="{ item: 'h-[38px] flex-1 justify-center rounded-md data-[state=on]:translate-y-px data-[state=on]:bg-well data-[state=on]:shadow-(--nf-key-pressed)' }"
                @update:model-value="(value) => typeof value === 'string' && value && save({ theme: value as AppSettings['theme'] })"
              >
                <template #leading="{ pressed }">
                  <StatusLed v-if="pressed" color="primary" size="sm" />
                </template>
              </UToggleGroup>
            </div>

            <div class="flex items-center justify-between gap-4 px-4 py-3.5">
              <div>
                <p id="sound-effects-label" class="label mb-1">Sound effects</p>
                <p class="text-[12px] text-muted">Chimes for incoming calls, joins, leaves and messages</p>
              </div>
              <USwitch
                :model-value="settings.soundEffectsEnabled"
                aria-labelledby="sound-effects-label"
                class="shrink-0"
                @update:model-value="(val) => save({ soundEffectsEnabled: val })"
              />
            </div>
          </div>
        </PanelSection>

        <!-- ── 06 BACKGROUND ── -->
        <PanelSection
          v-if="backgroundToggles.length || os === 'ios'"
          :index="6"
          :label="isDesktop ? 'Background & Tray' : 'Background'"
          class="pt-5"
          :class="MODULE"
          header-class="px-4 mb-1"
        >
          <div class="divide-y divide-seam-soft border-b border-seam-soft md:border-b-0">
            <template v-for="toggle in backgroundToggles" :key="toggle.key">
              <div class="flex items-center justify-between gap-4 px-4 py-3.5">
                <div>
                  <p :id="`${toggle.key}-label`" class="label mb-1">{{ toggle.label }}</p>
                  <p class="text-[12px] text-muted">{{ toggle.description }}</p>
                </div>
                <USwitch
                  :model-value="settings[toggle.key]"
                  :aria-labelledby="`${toggle.key}-label`"
                  class="shrink-0"
                  @update:model-value="(val) => onBackgroundToggle(toggle.key, val)"
                />
              </div>

              <!-- Android: battery optimization can still kill the service. -->
              <div v-if="android && toggle.key === 'runInBackground'" class="flex items-center justify-between gap-4 px-4 py-3.5">
                <div>
                  <p class="label mb-1">Battery optimization</p>
                  <p class="text-[12px] text-muted">
                    {{ batteryUnrestricted ? "Android lets Nafaq run in the background." : "Android may stop Nafaq in the background to save battery." }}
                  </p>
                </div>
                <span
                  v-if="batteryUnrestricted"
                  class="flex shrink-0 items-center gap-1.5 font-mono text-[10px] font-bold uppercase tracking-[0.1em] text-dimmed"
                >
                  <StatusLed color="success" size="sm" />Unrestricted
                </span>
                <div v-else class="flex shrink-0 flex-col items-end gap-1.5">
                  <span class="flex items-center gap-1.5 font-mono text-[10px] font-bold uppercase tracking-[0.1em] text-dimmed">
                    <StatusLed color="warning" size="sm" />Optimized
                  </span>
                  <UButton size="sm" color="neutral" label="Allow unrestricted" @click="onAllowUnrestricted" />
                </div>
              </div>
            </template>

            <div v-if="os === 'ios'" class="px-4 py-3.5">
              <p class="text-[12px] text-muted">
                Active calls keep going while the screen is locked. Otherwise iOS suspends Nafaq about 30 seconds after you leave it, so calls and messages can't arrive until you reopen it. It reconnects automatically.
              </p>
            </div>
          </div>
        </PanelSection>

        <!-- ── 07 ABOUT ── -->
        <PanelSection :index="7" label="About" class="pt-5" :class="MODULE" header-class="px-4 mb-1">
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
