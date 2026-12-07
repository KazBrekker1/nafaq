<script setup lang="ts">
import type { ChatMessage } from "~/composables/useChat";
import { formatTime } from "~/utils/format";

const { messages, displayName = "", peerNames = {} } = defineProps<{
  messages: ChatMessage[];
  displayName?: string;
  peerNames?: Record<string, string>;
}>();
const emit = defineEmits<{ send: [text: string]; close: [] }>();

const input = ref("");
const messagesEl = useTemplateRef<HTMLElement>("messages");

function submit() {
  const text = input.value.trim();
  if (!text) return;
  emit("send", text);
  input.value = "";
}

// Also watches the element so opening the sidebar lands on the latest
// message; flush 'post' so new rows are in the DOM before measuring.
watch([() => messages.length, messagesEl], () => {
  if (messagesEl.value) messagesEl.value.scrollTop = messagesEl.value.scrollHeight;
}, { immediate: true, flush: "post" });

const { height: viewportHeight, keyboardOpen } = useVisualViewport("100dvh");
</script>

<template>
  <!--
    Forced-dark panel: this sidebar only ever overlays the always-dark
    in-call video screen (app/pages/call.vue), so it intentionally does not
    follow the light/dark theme — it stays dark to match its host regardless
    of app color mode.
  -->
  <div
    class="fixed inset-x-0 top-0 z-40 flex w-full flex-col border-l-0 border-neutral-800 bg-neutral-950 safe-area-top safe-area-x sm:static sm:inset-auto sm:w-[280px] sm:border-l-2"
    :class="{ 'safe-area-bottom': !keyboardOpen }"
    :style="{ height: viewportHeight }"
  >
    <div class="flex items-center justify-between border-b-2 border-neutral-800 px-4 py-4">
      <span class="label">MESSAGES</span>
      <UButton
        icon="i-heroicons-x-mark"
        variant="ghost"
        color="neutral"
        size="sm"
        class="text-neutral-400 hover:text-neutral-100"
        aria-label="Close chat"
        @click="emit('close')"
      />
    </div>

    <div ref="messages" class="flex-1 overflow-y-auto">
      <div v-for="msg in messages" :key="msg.id"
        class="border-b border-neutral-800 px-5 py-3"
        :class="msg.sender === 'you' ? 'bg-neutral-900' : ''">
        <span class="text-[9px] tracking-widest" :class="msg.sender === 'you' ? 'text-primary' : 'text-neutral-500'">
          {{ msg.sender === "you" ? (displayName || "You") : (peerNames[msg.peerId || ""] || "Peer") }} · {{ formatTime(msg.timestamp) }}
        </span><br />
        <span class="mt-1 block select-text break-words text-xs text-neutral-200">{{ msg.text }}</span>
      </div>
      <div v-if="messages.length === 0" class="p-6 text-center text-xs text-neutral-500">No messages yet</div>
    </div>

    <form class="flex items-center gap-2 border-t-2 border-neutral-800 p-2" @submit.prevent="submit">
      <UInput
        v-model="input"
        placeholder="Type a message..."
        variant="none"
        enterkeyhint="send"
        class="min-w-0 flex-1 text-xs text-neutral-100 placeholder:text-neutral-500"
      />
      <UButton
        type="submit"
        icon="i-heroicons-paper-airplane"
        color="primary"
        size="sm"
        class="shrink-0"
        :disabled="!input.trim()"
        aria-label="Send message"
      />
    </form>
  </div>
</template>
