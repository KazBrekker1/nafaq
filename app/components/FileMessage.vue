<script setup lang="ts">
import { platform } from "@tauri-apps/plugin-os";
import type { DmMessage } from "~/composables/useDM";
import { formatSize } from "~/utils/format";

const { message } = defineProps<{ message: DmMessage }>();
const emit = defineEmits<{ accept: []; decline: [] }>();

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
// hand files to other apps: desktop only. Android/iOS keep files in private
// storage the opener can't share.
function isDesktop(): boolean {
  try {
    const os = platform();
    return os !== "android" && os !== "ios";
  } catch {
    // Outside Tauri (plain browser dev): fall back to the user agent.
    return !/android|iphone|ipad|ipod/i.test(navigator.userAgent);
  }
}
const canOpen = isDesktop();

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
</script>

<template>
  <div
    class="w-[260px] max-w-full border-2 bg-elevated"
    :class="[
      incoming ? '' : 'ml-auto',
      message.status === 'failed' || message.status === 'rejected' ? 'border-error/60' : 'border-primary',
    ]"
  >
    <!-- File info row -->
    <div class="flex items-center gap-2 px-3 py-2">
      <UIcon name="i-heroicons-document" class="shrink-0 text-base text-primary" />
      <div class="min-w-0 flex-1">
        <p class="truncate text-xs font-bold text-highlighted">{{ name }}</p>
        <p class="text-[10px] text-dimmed">{{ formatSize(size) }}</p>
      </div>
    </div>

    <!-- Offered -->
    <div v-if="message.status === 'offered' && incoming" class="border-t border-primary/40">
      <div class="grid grid-cols-2">
        <UButton label="ACCEPT" icon="i-heroicons-arrow-down-tray" variant="ghost" color="primary" size="xs" block class="tracking-widest" @click="emit('accept')" />
        <UButton label="DECLINE" variant="ghost" color="neutral" size="xs" block class="tracking-widest" @click="emit('decline')" />
      </div>
    </div>
    <div v-else-if="message.status === 'offered' || message.status === 'sending'" class="border-t border-primary/40 px-3 py-2">
      <p class="text-[10px] tracking-widest text-dimmed">WAITING FOR RECIPIENT…</p>
    </div>

    <!-- Receiving -->
    <div v-else-if="message.status === 'receiving'" class="border-t border-primary/40 px-3 py-2">
      <UProgress
        :model-value="incoming ? progressPct : null"
        :max="100"
        color="primary"
        size="xs"
      />
      <p class="mt-1 text-[9px] text-dimmed">
        <template v-if="incoming">
          {{ progressPct }}% · {{ formatSize(message.received ?? 0) }} / {{ formatSize(message.total || size) }}
        </template>
        <template v-else>RECIPIENT IS DOWNLOADING…</template>
      </p>
    </div>

    <!-- Failed / rejected -->
    <div v-else-if="message.status === 'failed' || message.status === 'rejected'" class="border-t border-error/60 px-3 py-2">
      <p class="text-[10px] font-bold tracking-widest text-error">
        {{ message.status === 'rejected' ? (incoming ? 'DECLINED' : 'DECLINED BY RECIPIENT') : 'TRANSFER FAILED' }}
      </p>
      <p v-if="message.failReason" class="mt-0.5 text-[10px] text-dimmed">{{ message.failReason }}</p>
      <UButton
        v-if="message.status === 'failed' && incoming"
        class="mt-1 tracking-widest"
        label="TRY AGAIN"
        variant="link"
        color="primary"
        size="xs"
        @click="emit('accept')"
      />
    </div>

    <!-- Completed -->
    <div v-else-if="message.status === 'completed'" class="border-t border-primary/40">
      <UButton
        v-if="showOpen"
        :label="isExecutable ? 'SHOW IN FOLDER' : 'OPEN'"
        variant="ghost"
        color="primary"
        size="xs"
        block
        class="tracking-widest"
        @click="openFile"
      />
      <p v-else class="px-3 py-2 text-[10px] font-bold tracking-widest text-primary">
        {{ incoming ? 'SAVED TO DOWNLOADS' : 'DELIVERED' }}
      </p>
    </div>
  </div>
</template>
