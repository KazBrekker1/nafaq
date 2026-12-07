<script setup lang="ts">
import QrScanner from "qr-scanner";

const open = defineModel<boolean>("open", { required: true });
const emit = defineEmits<{ scan: [ticket: string] }>();

const videoRef = useTemplateRef<HTMLVideoElement>("video");
// Must NOT be wrapped in Vue's reactive `ref()`: Vue proxies plain class
// instances, which broke `scanner.value !== instance` and immediately destroyed
// the camera stream right after start().
let scanner: QrScanner | null = null;
let startToken = 0;

const error = ref<string | null>(null);
const streaming = ref(false);

// The <video> only exists while the modal is open and no error is shown, so
// its ref is the single source of truth for the scanner's lifetime.
// `flush: "post"` ensures the modal portal has attached <video> to document.body
// before QrScanner's constructor checks `document.body.contains(el)`.
watch(
  videoRef,
  (el) => {
    if (el) void startScanner(el);
    else stopScanner();
  },
  { flush: "post" },
);

// Clear a previous camera error when reopening, so the video mounts again.
watch(open, (isOpen) => {
  if (isOpen) error.value = null;
  else stopScanner();
});

function formatCameraError(err: unknown): string {
  const raw = err instanceof Error ? err.message : String(err ?? "");
  if (/permission|denied|notallowed/i.test(raw)) {
    return "Camera access denied. Allow camera permission in system settings and try again.";
  }
  if (/not found|no camera|notfound/i.test(raw)) {
    return "No camera found on this device.";
  }
  return raw.trim() || "Could not open camera.";
}

async function startScanner(el: HTMLVideoElement) {
  stopScanner();
  const token = ++startToken;

  // Wait one microtask/frame so the modal portal element is fully in document.body.
  await nextTick();
  if (token !== startToken || !open.value || videoRef.value !== el) return;

  const instance = new QrScanner(
    el,
    (result) => {
      if (result.data) {
        instance.stop();
        emit("scan", result.data);
        open.value = false;
      }
    },
    {
      preferredCamera: "environment",
      highlightScanRegion: true,
      highlightCodeOutline: true,
      returnDetailedScanResult: true,
    },
  );
  scanner = instance;

  try {
    await instance.start();
    // The modal may have closed while start() was in flight — stopScanner
    // already ran, and a started orphan would hold the camera indefinitely.
    if (token !== startToken || scanner !== instance) {
      instance.destroy();
      return;
    }
    streaming.value = true;
  } catch (err) {
    if (token !== startToken || scanner !== instance) {
      instance.destroy();
      return;
    }
    scanner = null;
    instance.destroy();
    error.value = formatCameraError(err);
  }
}

function stopScanner() {
  startToken++;
  scanner?.destroy();
  scanner = null;
  streaming.value = false;
}

function closeScanner() {
  open.value = false;
}

onBeforeUnmount(stopScanner);
</script>

<template>
  <UModal v-model:open="open" title="Scan QR Code">
    <template #body>
      <UAlert
        v-if="error"
        color="error"
        variant="subtle"
        icon="i-heroicons-exclamation-triangle"
        :description="error"
      />
      <div v-else class="relative aspect-square w-full overflow-hidden border-2 border-default bg-black">
        <div v-if="!streaming" class="absolute inset-0 z-10 flex flex-col items-center justify-center gap-2 bg-black">
          <UIcon name="i-heroicons-camera" class="text-2xl text-dimmed" />
          <p class="text-xs text-muted">Opening camera...</p>
        </div>
        <video ref="video" playsinline muted autoplay class="h-full w-full object-cover" />
      </div>
    </template>

    <template #footer>
      <UButton label="Cancel" variant="outline" class="w-full" @click="closeScanner" />
    </template>
  </UModal>
</template>
