<script setup lang="ts">
import type { Contact } from "~/composables/useContacts";
import { relayHost } from "~/utils/format";

// Desktop (lg+) detail pane for the contact selected in the Contacts list:
// who, Call / Message, the full node ID to compare, and Rename / Block /
// Remove. The page owns the actions (the same ones its rows use) so the
// rename modal and the two-step remove stay in one place.
const { contact, online, confirmingRemove = false, hideHeader = false } = defineProps<{
  contact: Contact;
  online: boolean;
  /** Remove is armed: the next press removes. */
  confirmingRemove?: boolean;
  hideHeader?: boolean;
}>();
const emit = defineEmits<{ rename: []; toggleBlocked: []; remove: [] }>();

const { copy, copied } = useClipboard();
const relayUpdated = useTimeAgo(() => contact.relay_updated_at ?? 0);
</script>

<template>
  <div class="flex min-h-0 flex-1 flex-col">
    <PaneHeader v-if="!hideHeader">
      <template #title>
        <span class="label text-dimmed" aria-hidden="true">Contacts</span>
        <span class="font-mono text-[10px] font-bold text-dimmed" aria-hidden="true">/</span>
        <h2 class="label truncate text-highlighted">{{ contact.display_name }}</h2>
      </template>
    </PaneHeader>

    <div class="min-h-0 flex-1 overflow-y-auto">
      <div class="max-w-[640px]" :class="hideHeader ? 'px-5 py-5' : 'px-9 py-[30px]'">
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
                <span v-if="contact.relay_url" class="text-primary">· OWN RELAY</span>
              </template>
            </p>
          </div>
        </div>

        <!-- Presence is a hint, not a gate: a DM dials on demand. -->
        <div class="mt-6 flex flex-wrap gap-2.5">
          <UButton
            variant="solid"
            icon="i-lucide-phone"
            label="Voice"
            :disabled="contact.blocked"
            :to="`/dm/${contact.node_id}?call=1&audio=1`"
          />
          <UButton
            color="neutral"
            icon="i-lucide-video"
            label="Video"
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

        <!-- ── 02 RELAY (only when they run their own) ── -->
        <PanelSection v-if="contact.relay_url && !contact.blocked" :index="2" label="Relay" class="mt-[34px]">
          <LcdReadout :bezel="false" class="flex min-h-[40px] items-center gap-2 px-3 py-1.5 text-[10px] font-bold tracking-[0.14em]">
            <span class="truncate text-[11px] tracking-[0.06em]">{{ relayHost(contact.relay_url) }}</span>
            <span class="flex-1" />
            <span v-if="contact.relay_updated_at" class="shrink-0 text-lcd-dim uppercase">Updated {{ relayUpdated }}</span>
          </LcdReadout>
          <p class="mt-2.5 text-[12px] leading-[1.45] text-dimmed">
            Nafaq connects to {{ contact.display_name }}'s relay to reach them. The relay can see your IP address, never your calls or messages.
          </p>
        </PanelSection>

        <!-- ── 03 MANAGE ── -->
        <PanelSection :index="3" label="Manage" class="mt-[34px]">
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
