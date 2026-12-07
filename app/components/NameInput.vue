<script setup lang="ts">
import { invoke } from "@tauri-apps/api/core";

// Display name, saved persistently by default: debounced while typing and
// flushed on blur / unmount. useCall loads it at startup (get_pinned_name).
const model = defineModel<string>({ required: true });
const { placeholder = "Your name" } = defineProps<{ placeholder?: string }>();

const { namePinned } = useCall();
const toast = useToast();
const saved = ref(false);

let pendingName: string | null = null;

async function persist(name: string) {
  try {
    await invoke("set_pinned_name", { name: name.trim(), pinned: true });
    namePinned.value = true;
    saved.value = true;
  } catch (e) {
    toast.add({ title: "Could not save your name", description: String(e), color: "error" });
  }
}

function flushPersist() {
  if (pendingName === null) return;
  const name = pendingName;
  pendingName = null;
  void persist(name);
}

// The backend caps names at 64 UTF-8 bytes (not characters): an Arabic name
// hits that at ~32 characters, so trim by bytes rather than relying on
// maxlength alone.
const MAX_NAME_BYTES = 64;
const encoder = new TextEncoder();

function clampToBytes(name: string) {
  if (encoder.encode(name).length <= MAX_NAME_BYTES) return name;
  let out = "";
  for (const ch of name) {
    if (encoder.encode(out + ch).length > MAX_NAME_BYTES) break;
    out += ch;
  }
  return out;
}

// Programmatic updates (the startup load) mustn't write the name back.
let userEdited = false;

function onInput() {
  userEdited = true;
}

watch(() => model.value, (name) => {
  const clamped = clampToBytes(name);
  if (clamped !== name) {
    model.value = clamped;
    return;
  }
  if (!userEdited) return;
  saved.value = false;
  pendingName = name;
  // Debounce: the next keystroke (or unmount) cancels this pending save; an
  // early flush (blur / unmount) leaves pendingName null so a stray fire no-ops.
  const timer = setTimeout(flushPersist, 600);
  onWatcherCleanup(() => clearTimeout(timer));
});

// Flush rather than drop: leaving the page within the debounce window must
// still persist the last edit.
onUnmounted(flushPersist);
</script>

<template>
  <UInput
    v-model="model"
    :placeholder="placeholder"
    class="w-full"
    :maxlength="64"
    :ui="{ trailing: 'pe-3' }"
    @input="onInput"
    @blur="flushPersist"
    @keydown.enter="flushPersist"
  >
    <template #trailing>
      <UIcon v-if="saved" name="i-lucide-check" class="size-4 text-primary" aria-label="Saved" />
      <UIcon v-else name="i-lucide-pencil" class="size-4 text-dimmed" aria-hidden="true" />
    </template>
  </UInput>
</template>
