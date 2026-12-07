<script setup lang="ts">
// Blocking modal shown while the stored identity can't be loaded
// (identityStatus === "needs_recovery"): restore it from an encrypted
// backup, or start over with a fresh identity.
const { identityReason, expectedNodeId, importIdentityBackup, resetIdentity } = useNodeRuntime();
const toast = useToast();

const mode = ref<"choose" | "restore" | "reset">("choose");
const backup = ref("");
const passphrase = ref("");
const confirmText = ref("");
const busy = ref(false);
const error = ref<string | null>(null);

const canRestore = computed(() => backup.value.trim().startsWith("nafaq-id-v1:") && passphrase.value.length > 0);
const canReset = computed(() => confirmText.value.trim().toUpperCase() === "RESET");

function choose(next: typeof mode.value) {
  mode.value = next;
  error.value = null;
}

async function restore() {
  if (!canRestore.value || busy.value) return;
  busy.value = true;
  error.value = null;
  try {
    await importIdentityBackup(backup.value, passphrase.value);
    toast.add({ title: "Identity restored", color: "success" });
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}

async function reset() {
  if (!canReset.value || busy.value) return;
  busy.value = true;
  error.value = null;
  try {
    await resetIdentity();
    toast.add({ title: "New identity created", color: "success" });
  } catch (e) {
    error.value = String(e);
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <UModal
    :open="true"
    :dismissible="false"
    :close="false"
    title="Identity needs recovery"
    description="Nafaq couldn't load your saved identity on this device."
  >
    <template #body>
      <div class="space-y-4 text-[13px]">
        <p class="text-muted">
          Your identity is the key behind your node ID. Contacts know you by it.
          Restore it from an encrypted backup to keep the same node ID, or reset to
          start with a new one. Contacts will then need your new ID.
        </p>
        <div v-if="expectedNodeId" class="space-y-1">
          <p class="label">Expected node ID</p>
          <LcdReadout :bezel="false" class="p-2.5 text-[11px] leading-relaxed break-all select-text">
            {{ expectedNodeId }}
          </LcdReadout>
        </div>
        <p v-if="identityReason" class="font-mono text-[11px] text-dimmed">Reason: {{ identityReason }}</p>

        <div v-if="mode === 'choose'" class="grid gap-2">
          <UButton block variant="solid" icon="i-lucide-download" label="Restore from encrypted backup" @click="choose('restore')" />
          <UButton block color="error" icon="i-lucide-refresh-cw" label="Reset identity" @click="choose('reset')" />
        </div>

        <form v-else-if="mode === 'restore'" class="space-y-3" @submit.prevent="restore">
          <UFormField label="Backup" :ui="{ label: 'label mb-1' }">
            <UTextarea v-model="backup" :rows="3" autoresize placeholder="nafaq-id-v1:..." class="w-full" :ui="{ base: 'font-mono text-[12px] break-all' }" />
          </UFormField>
          <UFormField label="Passphrase" :ui="{ label: 'label mb-1' }">
            <UInput v-model="passphrase" type="password" autocomplete="current-password" class="w-full" />
          </UFormField>
          <div class="flex w-full gap-2">
            <UButton class="flex-1" block color="neutral" label="Back" :disabled="busy" @click="choose('choose')" />
            <UButton type="submit" variant="solid" class="flex-1" block label="Restore" :loading="busy" :disabled="!canRestore || busy" />
          </div>
        </form>

        <form v-else class="space-y-3" @submit.prevent="reset">
          <UAlert
            color="error"
            variant="subtle"
            icon="i-lucide-triangle-alert"
            description="A new node ID will be generated. The old identity can only come back from a backup."
          />
          <UFormField label="Type RESET to confirm" :ui="{ label: 'label mb-1' }">
            <UInput v-model="confirmText" placeholder="RESET" class="w-full" />
          </UFormField>
          <div class="flex w-full gap-2">
            <UButton class="flex-1" block color="neutral" label="Back" :disabled="busy" @click="choose('choose')" />
            <UButton type="submit" color="error" variant="solid" class="flex-1" block label="Reset identity" :loading="busy" :disabled="!canReset || busy" />
          </div>
        </form>

        <UAlert v-if="error" color="error" variant="subtle" icon="i-lucide-triangle-alert" :description="error" />
      </div>
    </template>
  </UModal>
</template>
