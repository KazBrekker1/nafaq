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
      <div class="space-y-4 text-xs">
        <p class="text-muted">
          Your identity is the key behind your node ID. Contacts know you by it.
          Restore it from an encrypted backup to keep the same node ID, or reset to
          start with a new one. Contacts will then need your new ID.
        </p>
        <div v-if="expectedNodeId" class="space-y-1">
          <p class="label">EXPECTED NODE ID</p>
          <p class="select-text break-all border-2 border-default bg-elevated p-2 font-mono text-[10px] text-highlighted">
            {{ expectedNodeId }}
          </p>
        </div>
        <p v-if="identityReason" class="text-[10px] text-dimmed">Reason: {{ identityReason }}</p>

        <div v-if="mode === 'choose'" class="grid gap-2">
          <UButton block icon="i-heroicons-arrow-down-tray" label="Restore from encrypted backup" @click="choose('restore')" />
          <UButton block color="error" variant="outline" icon="i-heroicons-arrow-path" label="Reset identity" @click="choose('reset')" />
        </div>

        <form v-else-if="mode === 'restore'" class="space-y-3" @submit.prevent="restore">
          <UFormField label="Backup" :ui="{ label: 'label mb-1' }">
            <UTextarea v-model="backup" :rows="3" autoresize placeholder="nafaq-id-v1:..." class="w-full font-mono" />
          </UFormField>
          <UFormField label="Passphrase" :ui="{ label: 'label mb-1' }">
            <UInput v-model="passphrase" type="password" autocomplete="current-password" class="w-full" />
          </UFormField>
          <UFieldGroup class="w-full">
            <UButton type="submit" class="flex-1" block label="Restore" :loading="busy" :disabled="!canRestore || busy" />
            <UButton class="flex-1" block variant="outline" label="Back" :disabled="busy" @click="choose('choose')" />
          </UFieldGroup>
        </form>

        <form v-else class="space-y-3" @submit.prevent="reset">
          <UAlert
            color="error"
            variant="subtle"
            icon="i-heroicons-exclamation-triangle"
            description="A new node ID will be generated. The old identity can only come back from a backup."
          />
          <UFormField label="Type RESET to confirm" :ui="{ label: 'label mb-1' }">
            <UInput v-model="confirmText" placeholder="RESET" class="w-full" />
          </UFormField>
          <UFieldGroup class="w-full">
            <UButton type="submit" color="error" class="flex-1" block label="Reset identity" :loading="busy" :disabled="!canReset || busy" />
            <UButton class="flex-1" block variant="outline" label="Back" :disabled="busy" @click="choose('choose')" />
          </UFieldGroup>
        </form>

        <UAlert v-if="error" color="error" variant="subtle" icon="i-heroicons-exclamation-triangle" :description="error" />
      </div>
    </template>
  </UModal>
</template>
