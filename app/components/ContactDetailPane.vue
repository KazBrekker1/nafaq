<script setup lang="ts">
import type { Contact } from "~/composables/useContacts";

// Desktop (lg+) detail pane for the contact selected in the Contacts list:
// who, Call / Message, the full node ID to compare, and Rename / Block /
// Remove. The page owns the actions (the same ones its rows use) so the
// rename modal and the two-step remove stay in one place.
const { contact, online, confirmingRemove = false } = defineProps<{
  contact: Contact;
  online: boolean;
  /** Remove is armed: the next press removes. */
  confirmingRemove?: boolean;
}>();
const emit = defineEmits<{ rename: []; toggleBlocked: []; remove: [] }>();

const { copy, copied } = useClipboard();
</script>

<template>
  <div class="flex min-h-0 flex-1 flex-col">
    <PaneHeader>
      <template #title>
        <span class="label text-dimmed" aria-hidden="true">Contacts</span>
        <span class="font-mono text-[10px] font-bold text-dimmed" aria-hidden="true">/</span>
        <h2 class="label truncate text-highlighted">{{ contact.display_name }}</h2>
      </template>
    </PaneHeader>

    <div class="min-h-0 flex-1 overflow-y-auto">
      <div class="max-w-[640px] px-9 py-[30px]">
        <div class="flex items-center gap-[18px]">
          <MonoAvatar
            :name="contact.display_name"
            size="xl"
            :led="contact.blocked ? undefined : (online ? 'success' : 'off')"
            class="text-lcd-ink"
          />
          <div class="min-w-0 flex-1">
            <p class="truncate text-[26px] leading-[1.1] font-bold text-highlighted select-text">{{ contact.display_name }}</p>
            <p class="mt-2 flex items-center gap-2 font-mono text-[10px] leading-none font-bold tracking-[0.14em] text-muted">
              <template v-if="contact.blocked">
                <StatusLed color="error" />
                <span class="text-error">BLOCKED</span>
              </template>
              <template v-else>
                <StatusLed :color="online ? 'success' : 'off'" />
                <span :class="online ? 'text-success' : ''">{{ online ? "ONLINE" : "OFFLINE" }}</span>
              </template>
            </p>
          </div>
        </div>

        <!-- Presence is a hint, not a gate: a DM dials on demand. -->
        <div class="mt-6 flex gap-2.5">
          <UButton
            variant="solid"
            icon="i-lucide-phone"
            label="Call"
            :disabled="contact.blocked"
            :to="`/dm/${contact.node_id}?call=1`"
          />
          <UButton color="neutral" icon="i-lucide-message-square" label="Message" :to="`/dm/${contact.node_id}`" />
        </div>

        <!-- ── 01 NODE ID ── -->
        <PanelSection :index="1" label="Node ID" class="mt-[34px]">
          <template #meta>
            <UButton
              size="xs"
              :color="copied ? 'primary' : 'neutral'"
              :icon="copied ? 'i-lucide-check' : 'i-lucide-copy'"
              :label="copied ? 'Copied' : 'Copy'"
              :aria-label="copied ? 'Node ID copied' : `Copy ${contact.display_name}'s node ID`"
              @click="copy(contact.node_id)"
            />
          </template>
          <NodeIdHex :node-id="contact.node_id" class="mt-1" />
          <p class="mt-2.5 text-[12px] leading-[1.45] text-dimmed">
            Compare this with {{ contact.display_name }}'s own screen to be sure you are talking to the right device.
          </p>
        </PanelSection>

        <!-- ── 02 MANAGE ── -->
        <PanelSection :index="2" label="Manage" class="mt-[34px]">
          <div class="flex flex-wrap gap-2.5">
            <UButton color="neutral" icon="i-lucide-pencil" label="Rename" @click="emit('rename')" />
            <span class="flex-1" />
            <UButton
              :color="contact.blocked ? 'neutral' : 'error'"
              icon="i-lucide-ban"
              :label="contact.blocked ? 'Unblock' : 'Block'"
              @click="emit('toggleBlocked')"
            />
            <UButton
              color="error"
              :variant="confirmingRemove ? 'solid' : 'subtle'"
              icon="i-lucide-trash-2"
              :label="confirmingRemove ? 'Press again to remove' : 'Remove'"
              @click="emit('remove')"
            />
          </div>
        </PanelSection>
      </div>
    </div>
  </div>
</template>
