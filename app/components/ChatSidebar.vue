<script setup lang="ts">
import type { ChatMessage } from "~/composables/useChat";
import { formatTime } from "~/utils/format";

const { messages, displayName = "", peerNames = {}, dockInset = 0 } = defineProps<{
  messages: ChatMessage[];
  displayName?: string;
  peerNames?: Record<string, string>;
  /** md–lg: height of the call dock (px), which the panel stops above. */
  dockInset?: number;
}>();
const emit = defineEmits<{ send: [text: string]; close: [] }>();

const input = ref("");
const messagesEl = useTemplateRef<HTMLElement>("messages");
const isMobile = typeof navigator !== "undefined" && /android|iphone|ipad|ipod/i.test(navigator.userAgent);

function submit() {
  const text = input.value.trim();
  if (!text) return;
  emit("send", text);
  input.value = "";
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === "Enter" && !e.shiftKey && !isMobile && !e.isComposing) {
    e.preventDefault();
    submit();
  }
}

// Also watches the element so opening the sidebar lands on the latest
// message; flush 'post' so new rows are in the DOM before measuring.
watch([() => messages.length, messagesEl], () => {
  if (messagesEl.value) messagesEl.value.scrollTop = messagesEl.value.scrollHeight;
}, { immediate: true, flush: "post" });

const { height: viewportHeight, keyboardOpen } = useVisualViewport("100dvh");

// Phones: full-screen overlay (side panel from sm), sized to the visual
// viewport for the on-screen keyboard. md–lg: slides over the right of the
// stage and stops above the dock so End stays reachable. lg+: a 320px
// column beside the stage.
const { isDesktop, isWide } = useLayoutBreakpoints();
const panelStyle = computed(() => {
  if (!isDesktop.value) return { height: viewportHeight.value };
  if (!isWide.value) return { bottom: `calc(${dockInset}px + env(safe-area-inset-bottom, 0px))` };
  return undefined;
});
</script>

<template>
  <!--
    Forced-dark panel: this sidebar only ever overlays the always-dark
    in-call video screen (app/pages/call.vue), so it intentionally does not
    follow the light/dark theme — it stays dark to match its host regardless
    of app color mode.
  -->
  <div
    class="dark fixed inset-x-0 top-0 z-40 flex w-full flex-col border-seam bg-default safe-area-top safe-area-x sm:static sm:inset-auto sm:w-[330px] sm:border-l md:absolute md:top-0 md:right-0 md:z-30 md:w-[320px] md:border-b md:shadow-(--nf-overlay) lg:static lg:z-auto lg:border-b-0 lg:shadow-none"
    :class="{ 'safe-area-bottom': !keyboardOpen }"
    :style="panelStyle"
  >
    <div class="flex h-[56px] shrink-0 items-center justify-between gap-2 border-b border-seam bg-panel px-4">
      <span class="flex items-center gap-2">
        <span class="nf-num" aria-hidden="true">02</span>
        <span class="label text-highlighted">Chat</span>
        <CountChip v-if="messages.length > 0" :value="messages.length" :label="`${messages.length} messages`" />
      </span>
      <UButton icon="i-lucide-x" color="neutral" size="sm" aria-label="Close chat" @click="emit('close')" />
    </div>

    <div ref="messages" class="flex-1 space-y-3.5 overflow-y-auto px-3.5 py-3.5">
      <div
        v-for="msg in messages"
        :key="msg.id"
        class="flex flex-col"
        :class="msg.sender === 'you' ? 'items-end' : 'items-start'"
      >
        <div
          class="mb-1.5 flex gap-2 font-mono text-[9px] leading-none font-bold tracking-[0.14em] text-dimmed uppercase"
          :class="msg.sender === 'you' ? 'flex-row-reverse' : ''"
        >
          <span :class="msg.sender === 'you' ? 'text-primary' : ''">
            {{ msg.sender === "you" ? (displayName || "You") : (peerNames[msg.peerId || ""] || "Peer") }}
          </span>
          <span>{{ formatTime(msg.timestamp) }}</span>
        </div>
        <div
          class="max-w-[85%] rounded-[4px] px-3 py-2 text-[13px] leading-[1.42] break-words whitespace-pre-wrap select-text"
          :class="msg.sender === 'you'
            ? 'rounded-tr-none bg-primary text-inverted'
            : 'rounded-tl-none border border-seam-soft bg-(--nf-bubble-in) text-default'"
        >
          <LinkifiedText :text="msg.text" :inverted="msg.sender === 'you'" />
        </div>
      </div>
      <p v-if="messages.length === 0" class="pt-6 text-center font-mono text-[10px] font-bold uppercase tracking-[0.14em] text-dimmed">
        No messages yet
      </p>
    </div>

    <form class="flex shrink-0 items-end gap-2 border-t border-seam bg-panel px-3 py-2.5" @submit.prevent="submit">
      <UTextarea
        v-model="input"
        :rows="1"
        autoresize
        :maxrows="4"
        placeholder="Message…"
        aria-label="Message"
        class="min-w-0 flex-1"
        @keydown="onKeydown"
      />
      <UButton
        type="submit"
        icon="i-lucide-send"
        variant="solid"
        class="shrink-0"
        :disabled="!input.trim()"
        aria-label="Send message"
      />
    </form>
  </div>
</template>
