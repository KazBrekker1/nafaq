<script setup lang="ts">
import { computed } from "vue";
import { useAppUpdate } from "~/composables/useAppUpdate";
import { formatMegabytes } from "~/utils/format";

const open = defineModel<boolean>("open", { required: true });

const {
  status,
  latestVersion,
  releaseNotes,
  downloadProgress,
  progressKnown,
  downloadedBytes,
  totalBytes,
  errorMessage,
  errorKind,
  updatePlatform,
  isBusy,
  downloadAndInstall,
  checkForUpdate,
} = useAppUpdate();

function assertNever(value: never): never {
  throw new Error(`Unhandled update status: ${value}`);
}

const isAndroid = computed(() => updatePlatform.value === "android");
const checking = computed(() => status.value === "checking");
// A failed check has nothing to install; a failed download/permission retries the install.
const checkFailed = computed(() => status.value === "error" && errorKind.value === "check");
const installFailed = computed(() => status.value === "error" && errorKind.value !== "check");

const title = computed(() => {
  switch (status.value) {
    case "idle":
    case "checking":
      return "CHECKING FOR UPDATES";
    case "available":
      return "UPDATE AVAILABLE";
    case "downloading":
      return "DOWNLOADING UPDATE";
    case "installing":
      return "INSTALLING UPDATE";
    case "ready":
      return "READY TO INSTALL";
    case "uptodate":
      return "NAFAQ IS UP TO DATE";
    case "unsupported":
      return "UPDATES UNAVAILABLE";
    case "error":
      if (errorKind.value === "permission") return "ALLOW INSTALLS";
      return errorKind.value === "check" ? "UPDATE CHECK FAILED" : "UPDATE FAILED";
    default:
      return assertNever(status.value);
  }
});

const description = computed(() => {
  const version = latestVersion.value ? `Nafaq v${latestVersion.value}` : "A new Nafaq release";
  switch (status.value) {
    case "idle":
    case "checking":
      return "Checking GitHub releases for a new Nafaq version.";
    case "available":
    case "downloading":
    case "installing":
    case "ready":
      return `${version} is ready to install.`;
    case "uptodate":
      return "You are already running the latest release.";
    case "unsupported":
      return updatePlatform.value === "ios"
        ? "Updates for this device come from the App Store."
        : "In-app updates are available in the Nafaq desktop and Android apps.";
    case "error":
      return errorKind.value === "check" ? "Nafaq could not check for updates." : `${version} could not be installed.`;
    default:
      return assertNever(status.value);
  }
});

const actionLabel = computed(() => {
  if (installFailed.value && errorKind.value !== "permission") return "Try again";
  if (isAndroid.value) return status.value === "available" ? "Download & install" : "Install";
  return "Update & restart";
});

// Nothing left to do on desktop once installing; Android keeps Install for the system dialog.
const showAction = computed(() =>
  ["available", "downloading", "ready"].includes(status.value) || installFailed.value,
);

// Hiding mid-download is fine: it carries on and the home footer shows its progress.
const dismissLabel = computed(() => (isBusy.value ? "Hide" : status.value === "ready" ? "Close" : "Later"));

function close() {
  open.value = false;
}
</script>

<template>
  <UModal
    v-model:open="open"
    :title="title"
    :description="description"
    :ui="{ content: 'md:max-w-[560px]' }"
  >
    <template #close>
      <UButton
        icon="i-lucide-x"
        color="neutral"
        variant="ghost"
        aria-label="Close update modal"
        @click="close"
      />
    </template>

    <template #body>
      <div class="space-y-4">
        <div
          v-if="releaseNotes && status !== 'error'"
          class="max-h-40 overflow-y-auto rounded-md border border-seam bg-module p-3.5 text-[13px] whitespace-pre-line text-muted"
        >
          {{ releaseNotes }}
        </div>

        <div v-if="checking" class="flex items-center gap-2 text-[13px] text-muted" role="status">
          <NafaqMark state="loading" :size="20" decorative />
          <span>Checking for updates…</span>
        </div>

        <div v-else-if="status === 'downloading'" class="space-y-2" role="status" aria-live="polite">
          <div class="flex items-center justify-between gap-2 font-mono text-[11px] tracking-[0.06em] text-muted">
            <!-- The bowl fills with the download (24 steps, the bar's grid). -->
            <span class="flex items-center gap-2">
              <NafaqMark :state="progressKnown ? 'update' : 'loading'" :value="downloadProgress / 100" :size="20" decorative />
              Downloading…
            </span>
            <span class="tabular-nums">
              <template v-if="progressKnown">{{ formatMegabytes(downloadedBytes) }} of {{ formatMegabytes(totalBytes ?? 0) }} · {{ downloadProgress }}%</template>
              <template v-else-if="downloadedBytes">{{ formatMegabytes(downloadedBytes) }}</template>
            </span>
          </div>
          <!-- Indeterminate when the size is unknown, so it never sits frozen at 0%. -->
          <UProgress :model-value="progressKnown ? downloadProgress : null" :max="100" />
        </div>

        <div v-else-if="status === 'installing'" class="flex items-center gap-2 text-[13px] text-muted" role="status">
          <NafaqMark state="loading" :size="20" decorative />
          <span>Installing — Nafaq will restart shortly.</span>
        </div>

        <div
          v-else-if="status === 'ready'"
          class="flex items-start gap-2.5 rounded-md border border-success/40 bg-module p-3.5 text-[13px] text-success"
          role="status"
        >
          <span class="nf-led mt-[6px]" data-color="success" aria-hidden="true" />
          <span>Downloaded. Confirm the install in the system dialog. If you closed it, tap Install to open it again.</span>
        </div>

        <div
          v-else-if="status === 'error'"
          class="flex items-start gap-2.5 rounded-md border bg-module p-3.5 text-[13px]"
          :class="errorKind === 'permission' ? 'border-warning/40 text-warning' : 'border-error/40 text-error'"
          role="alert"
        >
          <span class="nf-led mt-[6px]" :data-color="errorKind === 'permission' ? 'warning' : 'error'" aria-hidden="true" />
          <span>{{ errorMessage || "Update failed. Please try again." }}</span>
        </div>

        <div
          v-else-if="status === 'uptodate' || status === 'unsupported'"
          class="rounded-md border border-seam bg-module p-3.5 text-[13px] text-muted"
        >
          {{ description }}
        </div>

        <p v-else-if="status === 'available' && isAndroid" class="text-[13px] text-muted">
          Android will ask you to confirm the install.
        </p>
      </div>
    </template>

    <template #footer>
      <div class="flex w-full gap-2">
        <UButton color="neutral" class="flex-1 justify-center" @click="close">
          {{ dismissLabel }}
        </UButton>
        <UButton
          v-if="checkFailed"
          color="primary"
          variant="solid"
          class="flex-1 justify-center"
          icon="i-lucide-refresh-cw"
          @click="checkForUpdate"
        >
          Retry
        </UButton>
        <UButton
          v-else-if="showAction"
          color="primary"
          variant="solid"
          class="flex-1 justify-center"
          :icon="installFailed && errorKind !== 'permission' ? 'i-lucide-refresh-cw' : 'i-lucide-download'"
          :loading="status === 'downloading'"
          :disabled="isBusy"
          @click="downloadAndInstall"
        >
          {{ actionLabel }}
        </UButton>
      </div>
    </template>
  </UModal>
</template>
