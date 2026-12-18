<script setup lang="ts">
import type { DmMessage } from "~/composables/useDM";
import { formatVoiceDuration } from "~/utils/format";

const { message } = defineProps<{ message: DmMessage }>();

const { readVoiceNote } = useDM();
const toast = useToast();

const incoming = computed(() => message.direction === "in");
const loading = ref(false);
const playing = ref(false);
const currentMs = ref(0);
const totalMs = ref(message.voiceDurationMs ?? 0);

let audioEl: HTMLAudioElement | null = null;
let blobUrl: string | null = null;
let disposed = false;

function base64ToBlobUrl(b64: string, mime: string): string {
  const binary = atob(b64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  const blob = new Blob([bytes], { type: mime || "audio/webm" });
  return URL.createObjectURL(blob);
}

async function togglePlay() {
  if (loading.value || disposed) return;
  if (playing.value && audioEl) {
    audioEl.pause();
    playing.value = false;
    return;
  }
  if (!audioEl) {
    loading.value = true;
    try {
      const { dataBase64, mime } = await readVoiceNote(message.id || message.localPath || "");
      if (disposed) return;
      blobUrl = base64ToBlobUrl(dataBase64, mime);
      const el = new Audio(blobUrl);
      el.addEventListener("timeupdate", () => {
        currentMs.value = Math.round(el.currentTime * 1000);
      });
      el.addEventListener("loadedmetadata", () => {
        if (Number.isFinite(el.duration) && el.duration > 0) {
          totalMs.value = Math.round(el.duration * 1000);
        }
      });
      el.addEventListener("ended", () => {
        playing.value = false;
        currentMs.value = 0;
      });
      audioEl = el;
    } catch (e) {
      if (!disposed) {
        toast.add({ title: "Could not play voice note", description: String(e), color: "error" });
      }
      return;
    } finally {
      loading.value = false;
    }
  }
  if (disposed || !audioEl) return;
  try {
    await audioEl.play();
    if (disposed) {
      audioEl.pause();
      return;
    }
    playing.value = true;
  } catch (e) {
    if (!disposed) {
      toast.add({ title: "Could not play voice note", description: String(e), color: "error" });
    }
  }
}

const progress = computed(() => {
  if (!totalMs.value) return 0;
  return Math.min(1, currentMs.value / totalMs.value);
});

onUnmounted(() => {
  disposed = true;
  if (audioEl) {
    audioEl.pause();
    audioEl.src = "";
    audioEl = null;
  }
  if (blobUrl) {
    URL.revokeObjectURL(blobUrl);
    blobUrl = null;
  }
});
</script>

<template>
  <div
    class="flex w-[240px] max-w-full items-center gap-2.5 rounded-[4px] border px-2.5 py-2"
    :class="incoming
      ? 'rounded-tl-none border-seam-soft bg-(--nf-bubble-in) text-default'
      : 'rounded-tr-none border-(--nf-primary-border) bg-primary text-inverted'"
  >
    <UButton
      size="xs"
      :color="incoming ? 'primary' : 'neutral'"
      :variant="incoming ? 'solid' : 'subtle'"
      :icon="playing ? 'i-lucide-pause' : 'i-lucide-play'"
      :loading="loading"
      :aria-label="playing ? 'Pause voice note' : 'Play voice note'"
      class="shrink-0"
      @click="togglePlay"
    />
    <div class="min-w-0 flex-1 space-y-1">
      <div class="h-1.5 w-full overflow-hidden rounded-[2px]" :class="incoming ? 'bg-well' : 'bg-black/25'">
        <div
          class="h-full transition-[width] duration-100"
          :class="incoming ? 'bg-primary' : 'bg-white'"
          :style="{ width: `${Math.round(progress * 100)}%` }"
        />
      </div>
      <div class="flex items-center justify-between font-mono text-[9px] font-bold tracking-[0.12em] opacity-80">
        <span>VOICE</span>
        <span>{{ playing ? formatVoiceDuration(currentMs) : formatVoiceDuration(totalMs) }}</span>
      </div>
    </div>
  </div>
</template>
