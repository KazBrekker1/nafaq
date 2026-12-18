<script setup lang="ts">
import { convertFileSrc } from "@tauri-apps/api/core";
import type { DmMessage } from "~/composables/useDM";
import { formatSize } from "~/utils/format";
import type { NafaqMarkState } from "~/utils/nafaqMark";
import { isDesktopRuntime } from "~/utils/platform";

const { message } = defineProps<{ message: DmMessage }>();
const emit = defineEmits<{
  accept: [];
  decline: [];
  cancelDownload: [];
  cancelOffer: [];
  retryOffer: [];
}>();

const toast = useToast();
const incoming = computed(() => message.direction === "in");
const name = computed(() => message.fileName || "file");
const size = computed(() => message.fileSize ?? 0);

const progressPct = computed(() => {
  const total = message.total || size.value;
  if (!total) return 0;
  return Math.min(100, Math.round(((message.received ?? 0) / total) * 100));
});

// Opening/revealing needs a real filesystem path and an opener the OS lets
// hand files to other apps: native desktop only (not mobile or PWA).
const canOpen = isDesktopRuntime();

// Files we write carry no "downloaded from the internet" mark, so opening an
// executable a peer sent would run it without any OS prompt. Show those in
// the file manager instead.
const EXECUTABLE_EXTENSIONS = new Set([
  "exe", "msi", "msix", "appx", "bat", "cmd", "com", "scr", "pif", "cpl", "msc",
  "lnk", "url", "reg", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh",
  "hta", "jar", "app", "command", "tool", "pkg", "dmg", "sh", "bash", "zsh",
  "run", "bin", "appimage", "deb", "rpm", "desktop",
]);
const isExecutable = computed(() => {
  const ext = name.value.split(".").pop()?.toLowerCase() ?? "";
  return name.value.includes(".") && EXECUTABLE_EXTENSIONS.has(ext);
});

const IMAGE_EXTENSIONS = new Set(["png", "jpg", "jpeg", "gif", "webp", "bmp", "avif"]);
const isImage = computed(() => {
  const ext = name.value.split(".").pop()?.toLowerCase() ?? "";
  return name.value.includes(".") && IMAGE_EXTENSIONS.has(ext);
});

const imagePreviewFailed = ref(false);
const imagePreviewSrc = computed(() => {
  if (!isImage.value || !message.localPath || imagePreviewFailed.value) return null;
  if (message.status !== "completed" && incoming.value) return null;
  try {
    return convertFileSrc(message.localPath);
  } catch {
    return null;
  }
});

// Received files land in Downloads; the opener capability is scoped there.
const showOpen = computed(() =>
  canOpen && incoming.value && message.status === "completed" && Boolean(message.localPath));

async function openFile() {
  if (!message.localPath) return;
  try {
    const { openPath, revealItemInDir } = await import("@tauri-apps/plugin-opener");
    if (isExecutable.value) await revealItemInDir(message.localPath);
    else await openPath(message.localPath);
  } catch (e) {
    toast.add({ title: "Could not open file", description: String(e), color: "error" });
  }
}

// Card header: what this transfer is doing, led by the mark (study G3).
// The lining is the progress bar at seven-cell resolution, the next cell
// blinking as a cursor; pending offers sit at 0. The sender has no byte
// count while the recipient downloads, so that side shows loading.
const header = computed((): { label: string; mark: NafaqMarkState } => {
  switch (message.status) {
    case "offered": return { label: incoming.value ? "File offer" : "Offered", mark: "transfer" };
    case "sending": return { label: "Sending", mark: "transfer" };
    case "receiving": return { label: incoming.value ? "Receiving" : "Sending", mark: incoming.value ? "transfer" : "loading" };
    case "completed": return { label: incoming.value ? "Received" : "Sent", mark: "success" };
    case "rejected": return { label: "Declined", mark: "error" };
    case "cancelled": return { label: "Cancelled", mark: "idle" };
    case "failed": return { label: "Failed", mark: "error" };
    default: return { label: "File", mark: "idle" };
  }
});

// Extension printed on the file glyph: "PDF", "ZIP" …
const extension = computed(() => {
  const ext = name.value.includes(".") ? name.value.split(".").pop() ?? "" : "";
  return ext.slice(0, 4).toUpperCase() || "FILE";
});
</script>

<template>
  <div
    class="w-[270px] max-w-full overflow-hidden rounded-[5px] border bg-module"
    :class="[
      incoming ? '' : 'ml-auto',
      message.status === 'failed' || message.status === 'rejected' ? 'border-error/60' : 'border-(--nf-key-border)',
    ]"
  >
    <!-- Header: the mark + status label. History cards hold their result
         frame instead of replaying it. -->
    <div class="flex items-center gap-2 border-b border-seam-soft px-2.5 py-2">
      <NafaqMark
        :state="header.mark"
        :value="message.status === 'receiving' ? progressPct / 100 : 0"
        :size="20"
        decorative
        instant-on-mount
      />
      <span class="label text-[9px]">{{ header.label }}</span>
    </div>

    <!-- Inline image preview for completed local images -->
    <div v-if="imagePreviewSrc" class="border-b border-seam-soft bg-black">
      <img
        :src="imagePreviewSrc"
        :alt="name"
        class="max-h-[220px] w-full object-contain cursor-pointer"
        @error="imagePreviewFailed = true"
        @click="showOpen && openFile()"
      />
    </div>

    <!-- File glyph + name + size -->
    <div class="flex items-center gap-3 px-2.5 py-2.5">
      <span
        class="flex h-[42px] w-[34px] shrink-0 items-end justify-center rounded-[2px] bg-lcd pb-[5px] font-mono text-[8px] font-extrabold tracking-[0.08em] text-lcd-ink shadow-[inset_0_0_0_1px_#333]"
        aria-hidden="true"
      >{{ extension }}</span>
      <div class="min-w-0 flex-1">
        <p class="truncate text-[13.5px] font-bold text-highlighted">{{ name }}</p>
        <p class="mt-1 font-mono text-[10px] font-semibold tracking-[0.08em] text-dimmed">{{ formatSize(size) }}</p>
      </div>
    </div>

    <!-- Offered -->
    <div v-if="message.status === 'offered' && incoming" class="grid grid-cols-2 gap-2 px-2.5 pb-2.5">
      <UButton size="sm" variant="solid" icon="i-lucide-download" label="Accept" block @click="emit('accept')" />
      <UButton size="sm" color="neutral" label="Decline" block @click="emit('decline')" />
    </div>
    <div
      v-else-if="message.status === 'offered' || message.status === 'sending'"
      class="flex items-center justify-between gap-2 px-2.5 pb-2.5"
    >
      <p class="font-mono text-[9px] font-bold tracking-[0.14em] text-dimmed">
        WAITING FOR RECIPIENT…
      </p>
      <UButton
        v-if="!incoming"
        size="xs"
        color="neutral"
        label="Cancel"
        @click="emit('cancelOffer')"
      />
    </div>

    <!-- Receiving -->
    <div v-else-if="message.status === 'receiving'" class="space-y-2 px-2.5 pb-2.5">
      <LcdReadout :bezel="false" class="px-2.5 py-2">
        <SegmentMeter
          :value="incoming ? progressPct / 100 : null"
          :label="incoming ? `Downloading ${name}` : undefined"
        />
        <div class="mt-2 flex justify-between gap-2 text-[9px] font-bold tracking-[0.1em]">
          <template v-if="incoming">
            <span>{{ progressPct }}%</span>
            <span class="text-lcd-dim">{{ formatSize(message.received ?? 0) }} / {{ formatSize(message.total || size) }}</span>
          </template>
          <span v-else class="text-lcd-dim">RECIPIENT IS DOWNLOADING…</span>
        </div>
      </LcdReadout>
      <UButton
        v-if="incoming"
        size="xs"
        color="neutral"
        icon="i-lucide-x"
        label="Cancel download"
        block
        @click="emit('cancelDownload')"
      />
    </div>

    <!-- Cancelled -->
    <div v-else-if="message.status === 'cancelled'" class="px-2.5 pb-2.5">
      <p class="font-mono text-[10px] font-bold tracking-[0.14em] text-dimmed">
        CANCELLED
      </p>
      <UButton
        v-if="!incoming"
        class="mt-2"
        size="sm"
        color="neutral"
        icon="i-lucide-refresh-cw"
        label="Resend"
        block
        @click="emit('retryOffer')"
      />
      <UButton
        v-else
        class="mt-2"
        size="sm"
        color="neutral"
        icon="i-lucide-download"
        label="Download again"
        block
        @click="emit('accept')"
      />
    </div>

    <!-- Failed / rejected -->
    <div v-else-if="message.status === 'failed' || message.status === 'rejected'" class="px-2.5 pb-2.5">
      <p class="font-mono text-[10px] font-bold tracking-[0.14em] text-error">
        {{ message.status === 'rejected' ? (incoming ? 'DECLINED' : 'DECLINED BY RECIPIENT') : 'TRANSFER FAILED' }}
      </p>
      <p v-if="message.failReason" class="mt-1 text-[12px] text-muted">{{ message.failReason }}</p>
      <UButton
        v-if="message.status === 'failed' && incoming"
        class="mt-2"
        size="sm"
        color="neutral"
        icon="i-lucide-refresh-cw"
        label="Try again"
        block
        @click="emit('accept')"
      />
      <UButton
        v-else-if="!incoming"
        class="mt-2"
        size="sm"
        color="neutral"
        icon="i-lucide-refresh-cw"
        label="Resend"
        block
        @click="emit('retryOffer')"
      />
    </div>

    <!-- Completed -->
    <div v-else-if="message.status === 'completed'" class="px-2.5 pb-2.5">
      <UButton
        v-if="showOpen"
        size="sm"
        color="neutral"
        :label="isExecutable ? 'Show in folder' : 'Open'"
        block
        @click="openFile"
      />
      <p v-else class="font-mono text-[10px] font-bold tracking-[0.14em] text-primary">
        {{ incoming ? 'SAVED TO DOWNLOADS' : 'DELIVERED' }}
      </p>
    </div>
  </div>
</template>
