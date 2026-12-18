<script setup lang="ts">
// Slide in/out is driven by the <Transition> around this component in app.vue.
defineProps<{ callerName: string }>();
const emit = defineEmits<{ accept: []; acceptAudio: []; decline: [] }>();

const { playIncomingRing } = useNotificationSounds();

let stopRing: (() => void) | null = null;

onMounted(() => {
  stopRing = playIncomingRing();
});

onUnmounted(() => {
  stopRing?.();
});

// Stop ringing on the tap itself rather than after the leave transition.
function respond(action: "accept" | "acceptAudio" | "decline") {
  stopRing?.();
  stopRing = null;
  if (action === "accept") emit("accept");
  else if (action === "acceptAudio") emit("acceptAudio");
  else emit("decline");
}
</script>

<template>
  <div
    class="fixed top-0 right-0 left-0 z-50 border-b border-seam bg-panel shadow-(--nf-overlay) md:left-[calc(72px+env(safe-area-inset-left,0px))]"
    style="padding-top: env(safe-area-inset-top, 0px);"
    role="alertdialog"
    aria-labelledby="incoming-call-title"
    aria-describedby="incoming-call-name"
  >
    <div class="mx-auto flex max-w-2xl items-center gap-3 px-4 py-3">
      <!-- Two copies of the lining step out of the tunnel toward you. -->
      <NafaqMark state="call-incoming" :size="40" decorative />
      <div class="min-w-0 flex-1">
        <p id="incoming-call-title" class="label text-primary">
          Incoming call
        </p>
        <p id="incoming-call-name" class="mt-1.5 truncate text-[16px] font-bold text-highlighted">
          {{ callerName }}
        </p>
      </div>

      <UButton
        label="Decline"
        icon="i-lucide-phone-off"
        color="error"
        variant="solid"
        class="shrink-0"
        :ui="{ label: 'hidden min-[380px]:inline' }"
        aria-label="Decline call"
        @click="respond('decline')"
      />

      <UButton
        label="Audio"
        icon="i-lucide-phone"
        color="neutral"
        class="shrink-0"
        :ui="{ label: 'hidden sm:inline' }"
        aria-label="Accept audio only"
        title="Accept audio only"
        @click="respond('acceptAudio')"
      />

      <UButton
        label="Video"
        icon="i-lucide-video"
        color="success"
        variant="solid"
        class="shrink-0"
        :ui="{ label: 'hidden min-[420px]:inline' }"
        aria-label="Accept video call"
        @click="respond('accept')"
      />
    </div>
  </div>
</template>
