<script setup lang="ts">
import { formatRelativeTime, avatarLetter, relayStatusColor } from "~/utils/format";

const {
  connectionProgress, relayStatus, nodeError, displayName, namePinned, state: callState, error: callError, createCall,
} = useCall();
const { retryRelay } = useNodeRuntime();
const { contacts, displayName: contactDisplayName, isContact } = useContacts();
const { isOnline } = usePresence();
const { conversationList } = useDM();
const toast = useToast();
const appVersion = useRuntimeConfig().public.appVersion;
const {
  status: updateStatus, errorKind: updateErrorKind, isUpdateAvailable, hasUpdate, latestVersion, dismissedVersion,
  downloadProgress, progressKnown, startUpdateChecks, shouldPromptFor, dismissUpdate,
} = useAppUpdate();
const showUpdateModal = ref(false);
const now = useNow({ scheduler: (cb) => useIntervalFn(cb, 60_000) });

function openUpdateModal() {
  showUpdateModal.value = true;
}

// ── First run: no display name yet ───────────────────────
// Latched (not a plain computed on the name) so the card doesn't vanish on
// the first keystroke. Waits for the stored name to have loaded.
const showNamePrompt = ref(false);
watch(namePinned, (loaded) => {
  if (loaded !== null && !displayName.value.trim()) showNamePrompt.value = true;
}, { immediate: true });

// ── Calls ────────────────────────────────────────────────

const joinModalOpen = ref(false);
// "ringing" is the incoming-call banner, not a call to go back to.
const callBusy = computed(() => callState.value !== "idle" && callState.value !== "ringing");

// A group call: create a ticket, then share it from the /call lobby.
async function startCall() {
  if (callBusy.value) {
    navigateTo("/call");
    return;
  }
  const ticket = await createCall();
  if (!ticket) {
    toast.add({ title: "Could not start a call", description: callError.value ?? undefined, color: "error" });
    return;
  }
  navigateTo("/call");
}

// ── Relay ────────────────────────────────────────────────

const relayRetrying = ref(false);
const relayTrouble = computed(() => relayStatus.value === "degraded" || relayStatus.value === "offline");

async function onRetryRelay() {
  relayRetrying.value = true;
  try {
    await retryRelay();
  } catch (e) {
    toast.add({ title: "Relay retry failed", description: String(e), color: "error" });
  } finally {
    relayRetrying.value = false;
  }
}

// ── Online contacts ──────────────────────────────────────

const onlineContacts = computed(() =>
  contacts.value.filter(c => !c.blocked && isOnline(c.node_id))
);

// ── Updates ──────────────────────────────────────────────
// Silent checks on launch, every few hours and on returning to the app. A new
// release opens the modal by itself once; after that the footer is the reminder.

onMounted(() => {
  startUpdateChecks();
});

watch(isUpdateAvailable, (available) => {
  const version = latestVersion.value;
  if (available && version && version !== dismissedVersion.value && shouldPromptFor(version)) openUpdateModal();
}, { immediate: true });

const updateFooterLabel = computed(() => {
  switch (updateStatus.value) {
    case "downloading": return progressKnown.value ? `Downloading update · ${downloadProgress.value}%` : "Downloading update…";
    case "installing": return "Installing update…";
    case "ready": return `Install v${latestVersion.value}`;
    case "error": return updateErrorKind.value === "permission" ? "Allow installs to update" : "Update failed · retry";
    default: return `Update to v${latestVersion.value}`;
  }
});

watch(showUpdateModal, (open) => {
  if (!open && isUpdateAvailable.value) dismissUpdate();
});

// ── Recent activity ──────────────────────────────────────

interface RecentItem {
  nodeId: string;
  name: string;
  preview: string;
  timestamp: number;
  unread: number;
}

// Chats only: message requests live on the Messages page.
const recentItems = computed<RecentItem[]>(() => conversationList.value
  .filter(item => item.lastMessage && (!item.isRequest || isContact(item.peerId)))
  .slice(0, 5)
  .map((item) => {
    const last = item.lastMessage!;
    const preview = last.kind === "text"
      ? (last.content.length > 40 ? last.content.slice(0, 40) + "…" : last.content)
      : `[File] ${last.fileName ?? "file"}`;
    return {
      nodeId: item.peerId,
      name: contactDisplayName(item.peerId),
      preview,
      timestamp: last.timestamp,
      unread: item.unreadCount,
    };
  }));
</script>

<template>
  <div class="min-h-full bg-default pb-4">

    <!-- Header -->
    <div class="sticky top-0 z-10 border-b border-default bg-default px-5 py-4">
      <h1 class="label">HOME</h1>
    </div>

    <div class="mx-auto max-w-xl space-y-4 p-4">

      <!-- ── FIRST RUN: NAME ── -->
      <UCard v-if="showNamePrompt" :ui="{ body: 'space-y-2' }">
        <div class="flex items-center justify-between gap-2">
          <p class="label">WHAT SHOULD PEOPLE CALL YOU?</p>
          <UButton
            v-if="displayName.trim()"
            size="xs"
            variant="ghost"
            label="Done"
            @click="() => { showNamePrompt = false }"
          />
        </div>
        <p class="text-[10px] text-muted">Shown to people you call or message. Saved on this device.</p>
        <NameInput v-model="displayName" placeholder="Your display name" />
      </UCard>

      <!-- ── CALL ACTIONS ── -->
      <div class="grid grid-cols-2 gap-3">
        <UButton
          block
          size="lg"
          icon="i-heroicons-video-camera"
          :label="callBusy ? 'Back to call' : 'Start call'"
          :loading="callState === 'creating'"
          :disabled="callState === 'ringing'"
          @click="startCall"
        />
        <UButton
          block
          size="lg"
          variant="outline"
          icon="i-heroicons-phone-arrow-down-left"
          label="Join call"
          :disabled="callState !== 'idle'"
          @click="() => { joinModalOpen = true }"
        />
      </div>

      <!-- ── IDENTITY CARD ── -->
      <UCard>
        <IdentityCard />

        <div class="mt-4 space-y-2">
          <ConnectionProgress :step="connectionProgress" />
          <div class="flex items-center justify-between gap-3 text-[10px] tracking-wider">
            <span class="text-muted">RELAY</span>
            <UBadge :color="relayStatusColor(relayStatus)" variant="subtle">{{ relayStatus.toUpperCase() }}</UBadge>
          </div>
          <p v-if="nodeError" class="text-[10px] text-error">
            {{ nodeError }}
          </p>
          <UButton
            v-if="relayTrouble"
            size="xs"
            variant="subtle"
            color="warning"
            icon="i-heroicons-arrow-path"
            label="Retry relay"
            :loading="relayRetrying"
            @click="onRetryRelay"
          />
        </div>
      </UCard>

      <!-- ── ONLINE NOW ── -->
      <UCard>
        <template #header>
          <p class="label">
            ONLINE NOW
            <span v-if="onlineContacts.length > 0" class="ml-1 text-primary">({{ onlineContacts.length }})</span>
          </p>
        </template>

        <UEmpty
          v-if="contacts.length === 0"
          icon="i-heroicons-user-plus"
          title="No contacts yet"
          description="Add your first contact to get started."
        >
          <template #actions>
            <UButton variant="solid" color="primary" @click="() => { navigateTo('/contacts') }">+ Add contact</UButton>
          </template>
        </UEmpty>

        <UEmpty
          v-else-if="onlineContacts.length === 0"
          icon="i-heroicons-signal-slash"
          description="No contacts online right now."
        />

        <div v-else class="flex gap-3 overflow-x-auto">
          <div
            v-for="contact in onlineContacts"
            :key="contact.node_id"
            class="w-28 shrink-0 border-2 border-(--ui-border-accented) p-3 transition-colors hover:bg-elevated"
          >
            <NuxtLink :to="`/dm/${contact.node_id}`" class="block">
              <UAvatar
                :text="avatarLetter(contact.display_name)"
                color="primary"
                size="md"
                class="mx-auto mb-2"
              />
              <p class="mb-2 truncate text-center text-[10px] font-bold text-highlighted">
                {{ contact.display_name }}
              </p>
            </NuxtLink>
            <div class="flex justify-center gap-1">
              <UTooltip text="Message">
                <UButton
                  icon="i-heroicons-envelope"
                  variant="ghost"
                  color="neutral"
                  square
                  aria-label="Message"
                  :to="`/dm/${contact.node_id}`"
                />
              </UTooltip>
              <UTooltip text="Call">
                <UButton
                  icon="i-heroicons-phone"
                  variant="ghost"
                  color="neutral"
                  square
                  aria-label="Call"
                  :to="`/dm/${contact.node_id}?call=1`"
                />
              </UTooltip>
            </div>
          </div>
        </div>
      </UCard>

      <!-- ── RECENT ── -->
      <UCard>
        <template #header>
          <p class="label">RECENT</p>
        </template>

        <UEmpty
          v-if="recentItems.length === 0"
          icon="i-heroicons-chat-bubble-left-right"
          description="No recent activity."
        />

        <div v-else class="-mx-4 -my-4 divide-y divide-default sm:-mx-6 sm:-my-6">
          <NuxtLink
            v-for="item in recentItems"
            :key="item.nodeId"
            :to="`/dm/${item.nodeId}`"
            class="flex items-center gap-3 px-4 py-3 transition-colors hover:bg-elevated sm:px-6"
          >
            <div
              class="h-2 w-2 shrink-0 rounded-full"
              :class="item.unread > 0 ? 'bg-primary' : 'bg-transparent'"
            />
            <div class="min-w-0 flex-1">
              <div class="flex items-center justify-between gap-2">
                <span class="truncate text-xs font-bold text-highlighted">
                  {{ item.name }}
                </span>
                <span class="shrink-0 text-[10px] text-muted">
                  {{ formatRelativeTime(item.timestamp, now.getTime()) }}
                </span>
              </div>
              <div class="mt-0.5 flex items-center justify-between gap-2">
                <p class="truncate text-[10px] text-muted">{{ item.preview }}</p>
                <UBadge v-if="item.unread > 0" color="primary" class="shrink-0">
                  {{ item.unread }}
                </UBadge>
              </div>
            </div>
            <UIcon name="i-heroicons-chevron-right" class="shrink-0 text-base text-muted" />
          </NuxtLink>
        </div>
      </UCard>

    </div>

    <footer class="mx-auto max-w-xl border-t border-default px-4 py-3 text-center text-[10px] tracking-wider text-muted">
      <span>Nafaq v{{ appVersion }}</span>
      <UButton
        v-if="hasUpdate"
        size="xs"
        variant="subtle"
        :color="updateStatus === 'error' ? (updateErrorKind === 'permission' ? 'warning' : 'error') : 'primary'"
        class="ml-2"
        @click="openUpdateModal"
      >
        {{ updateFooterLabel }}
      </UButton>
      <UButton
        v-else-if="updateStatus === 'error'"
        size="xs"
        variant="link"
        color="error"
        class="ml-2"
        @click="openUpdateModal"
      >
        Update check failed
      </UButton>
    </footer>

    <AppUpdateModal v-model:open="showUpdateModal" />
    <JoinCallModal v-model:open="joinModalOpen" />

  </div>
</template>
