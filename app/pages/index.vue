<script setup lang="ts">
import { formatRelativeTime, truncateNodeId } from "~/utils/format";

const {
  nodeId, displayName, namePinned, state: callState, error: callError, createCall,
} = useCall();
const { irohVersion } = useNodeRuntime();
const { getShareAddress } = useRelayConfig();
const { contacts, displayName: contactDisplayName, isContact, isBlocked } = useContacts();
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

// ── Identity ─────────────────────────────────────────────

const { copy: copyToClipboard, copied: nodeIdCopied } = useClipboard();
async function copyNodeId() {
  if (!nodeId.value) return;
  try {
    const share = await getShareAddress();
    await copyToClipboard(share.address || nodeId.value);
  } catch {
    await copyToClipboard(nodeId.value);
  }
}
const qrModalOpen = ref(false);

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

// Chats only: message requests live on the Messages page; blocked peers are hidden.
const recentItems = computed<RecentItem[]>(() => conversationList.value
  .filter(item => item.lastMessage && !isBlocked(item.peerId) && (!item.isRequest || isContact(item.peerId)))
  .slice(0, 5)
  .map((item) => {
    const last = item.lastMessage!;
    const preview = last.kind === "text"
      ? (last.content.length > 40 ? last.content.slice(0, 40) + "…" : last.content)
      : last.kind === "voice"
        ? "[Voice note]"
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
  <!-- Phones: one column. Desktop: a 680px column, then two columns of
       modules once the pane is 896px wide (a container query on the pane). -->
  <div class="@container mx-auto min-h-full max-w-2xl bg-default pb-6 md:max-w-none md:pb-8">
    <PaneHeader index="01" label="Home" />

    <!-- ── FIRST RUN: NAME ── -->
    <section
      v-if="showNamePrompt"
      aria-labelledby="name-prompt-title"
      class="border-b border-seam-soft bg-primary/5 px-4 py-4 shadow-[inset_2px_0_0_var(--ui-primary)]"
    >
      <div class="mb-1.5 flex items-center justify-between gap-2">
        <h2 id="name-prompt-title" class="label text-primary">What should people call you?</h2>
        <UButton
          v-if="displayName.trim()"
          size="sm"
          variant="ghost"
          color="neutral"
          label="Done"
          @click="() => { showNamePrompt = false }"
        />
      </div>
      <p class="mb-3 text-[13px] text-muted">Shown to people you call or message. Saved on this device.</p>
      <NameInput v-model="displayName" placeholder="Your display name" />
    </section>

    <div
      class="md:mx-auto md:max-w-[680px] md:px-4 md:pt-2 @min-[896px]:grid @min-[896px]:max-w-[1240px] @min-[896px]:grid-cols-2 @min-[896px]:gap-x-9 @min-[896px]:pt-3"
    >
      <!-- Left: node, call keys -->
      <div>
        <!-- ── 01 NODE ── -->
        <PanelSection :index="1" label="Node" :meta="irohVersion ? `Iroh ${irohVersion}` : 'Iroh'" class="px-4 pt-4">
          <NodeStatusLcd />
          <div class="mt-3.5 flex items-center justify-between gap-3 px-0.5">
            <div class="flex min-w-0 items-baseline gap-2.5">
              <span class="label">You</span>
              <span class="truncate text-[15px] font-bold text-highlighted">{{ displayName || "—" }}</span>
            </div>
            <div class="flex shrink-0 gap-2">
              <UButton size="sm" color="neutral" icon="i-lucide-qr-code" label="QR" :disabled="!nodeId" @click="() => { qrModalOpen = true }" />
              <UButton
                size="sm"
                :color="nodeIdCopied ? 'primary' : 'neutral'"
                :icon="nodeIdCopied ? 'i-lucide-check' : 'i-lucide-copy'"
                :label="nodeIdCopied ? 'Copied' : 'Copy'"
                :aria-label="nodeIdCopied ? 'Node ID copied' : 'Copy node ID'"
                :disabled="!nodeId"
                @click="copyNodeId"
              />
            </div>
          </div>
        </PanelSection>

        <!-- ── 02 CALL ── -->
        <PanelSection :index="2" label="Call" class="px-4 pt-6">
          <div class="grid grid-cols-2 gap-2.5">
            <UButton
              size="xl"
              color="primary"
              variant="solid"
              class="h-[100px] flex-col items-stretch justify-between rounded-[6px] p-3 text-left md:h-[112px] md:px-3.5"
              :disabled="callState === 'ringing' || callState === 'creating'"
              :aria-busy="callState === 'creating'"
              @click="startCall"
            >
              <span class="flex items-center justify-between">
                <!-- On the violet key the mark takes the key's ink. -->
                <NafaqMark
                  v-if="callState === 'creating'"
                  state="loading"
                  :size="20"
                  decorative
                  class="[--nm-dot:currentColor] [--nm-ring:currentColor]"
                />
                <UIcon v-else name="i-lucide-video" class="size-5" />
                <span class="text-[9px] opacity-60" aria-hidden="true">A</span>
              </span>
              <span class="block">
                <span class="block text-[15px] font-extrabold leading-tight tracking-[0.14em]">{{ callBusy ? "Back to call" : "Start" }}</span>
                <span class="mt-1 block whitespace-normal text-[9px] font-semibold leading-snug tracking-[0.1em] opacity-75">
                  {{ callBusy ? "Return to the call" : "New call · share ticket" }}
                </span>
              </span>
            </UButton>
            <UButton
              size="xl"
              color="neutral"
              class="h-[100px] flex-col items-stretch justify-between rounded-[6px] p-3 text-left md:h-[112px] md:px-3.5"
              :disabled="callState !== 'idle'"
              @click="() => { joinModalOpen = true }"
            >
              <span class="flex items-center justify-between">
                <UIcon name="i-lucide-ticket" class="size-5" />
                <span class="text-[9px] opacity-60" aria-hidden="true">B</span>
              </span>
              <span class="block">
                <span class="block text-[15px] font-extrabold leading-tight tracking-[0.14em]">Join</span>
                <span class="mt-1 block whitespace-normal text-[9px] font-semibold leading-snug tracking-[0.1em] opacity-75">
                  Paste or scan a ticket
                </span>
              </span>
            </UButton>
          </div>
        </PanelSection>
      </div>

      <!-- Right: who's online, recent chats -->
      <div>
        <!-- ── 03 ONLINE NOW ── -->
        <PanelSection :index="3" label="Online now" :count="onlineContacts.length" class="pt-6 @min-[896px]:pt-4" header-class="px-4">
          <UEmpty
            v-if="contacts.length === 0"
            icon="i-lucide-user-plus"
            title="No contacts yet"
            description="Add your first contact to get started."
            class="mx-4 rounded-md border border-dashed border-seam py-6"
          >
            <template #actions>
              <UButton variant="solid" icon="i-lucide-plus" label="Add contact" @click="() => { navigateTo('/contacts') }" />
            </template>
          </UEmpty>

          <p
            v-else-if="onlineContacts.length === 0"
            class="mx-4 rounded-md border border-dashed border-seam px-4 py-5 text-center text-[13px] text-muted"
          >
            No contacts online right now.
          </p>

          <!-- Phones: a sideways strip. Desktop: a grid of cartridges. -->
          <ul
            v-else
            class="flex gap-2.5 overflow-x-auto px-4 pb-1 md:grid md:grid-cols-[repeat(auto-fill,minmax(132px,1fr))] md:gap-3 md:overflow-visible"
            aria-label="Contacts online now"
          >
            <li
              v-for="contact in onlineContacts"
              :key="contact.node_id"
              class="w-[112px] shrink-0 rounded-[5px] border border-(--nf-key-border) bg-module p-2.5 md:w-auto md:p-3"
            >
              <NuxtLink
                :to="`/dm/${contact.node_id}`"
                class="block rounded-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary"
              >
                <MonoAvatar :name="contact.display_name" led="success" />
                <span class="mt-2 block truncate text-[13px] font-bold text-highlighted">{{ contact.display_name }}</span>
                <span class="mt-0.5 block truncate font-mono text-[9px] font-semibold tracking-[0.04em] text-dimmed">
                  {{ truncateNodeId(contact.node_id).replace("...", "…") }}
                </span>
              </NuxtLink>
              <div class="mt-2.5 flex gap-1.5">
                <UButton
                  size="sm"
                  color="neutral"
                  icon="i-lucide-message-square"
                  class="w-auto flex-1"
                  :aria-label="`Message ${contact.display_name}`"
                  :to="`/dm/${contact.node_id}`"
                />
                <UButton
                  size="sm"
                  color="neutral"
                  icon="i-lucide-phone"
                  class="w-auto flex-1"
                  :aria-label="`Voice call ${contact.display_name}`"
                  :to="`/dm/${contact.node_id}?call=1&audio=1`"
                />
              </div>
            </li>
          </ul>
        </PanelSection>

        <!-- ── 04 RECENT ── -->
        <PanelSection :index="4" label="Recent" class="pt-6" header-class="px-4 mb-1">
          <p v-if="recentItems.length === 0" class="mx-4 rounded-md border border-dashed border-seam px-4 py-5 text-center text-[13px] text-muted">
            No recent activity.
          </p>

          <ul
            v-else
            class="divide-y divide-seam-soft border-b border-seam-soft md:mx-4 md:overflow-hidden md:rounded-[5px] md:border md:border-seam"
          >
            <li v-for="(item, idx) in recentItems" :key="item.nodeId">
              <NuxtLink
                :to="`/dm/${item.nodeId}`"
                class="flex min-h-[68px] items-center gap-3 px-4 py-3 transition-colors hover:bg-elevated/50 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary md:hover:bg-(--nf-row-hover)"
              >
                <span class="w-[14px] font-mono text-[9px] font-bold tracking-[0.04em] text-dimmed" aria-hidden="true">
                  {{ String(idx + 1).padStart(2, "0") }}
                </span>
                <StatusLed :color="item.unread > 0 ? 'primary' : 'off'" :class="{ invisible: item.unread === 0 }" />
                <div class="min-w-0 flex-1">
                  <div class="flex items-baseline justify-between gap-2">
                    <span class="truncate text-[15px] font-bold text-highlighted">{{ item.name }}</span>
                    <span class="shrink-0 font-mono text-[10px] font-semibold uppercase tracking-[0.06em] text-dimmed">
                      {{ formatRelativeTime(item.timestamp, now.getTime()) }}
                    </span>
                  </div>
                  <div class="mt-1 flex items-center justify-between gap-2">
                    <p class="truncate text-[13px]" :class="item.unread > 0 ? 'text-default' : 'text-muted'">{{ item.preview }}</p>
                    <CountChip v-if="item.unread > 0" :value="item.unread" :label="`${item.unread} unread`" />
                  </div>
                </div>
              </NuxtLink>
            </li>
          </ul>
        </PanelSection>
      </div>
    </div>

    <footer class="mt-6 flex flex-wrap items-center justify-center gap-2 px-4 text-center md:mt-8">
      <span class="font-mono text-[10px] font-bold uppercase tracking-[0.14em] text-dimmed">Nafaq v{{ appVersion }}</span>
      <UButton
        v-if="hasUpdate"
        size="sm"
        variant="subtle"
        :color="updateStatus === 'error' ? (updateErrorKind === 'permission' ? 'warning' : 'error') : 'primary'"
        @click="openUpdateModal"
      >
        {{ updateFooterLabel }}
      </UButton>
      <UButton
        v-else-if="updateStatus === 'error'"
        size="sm"
        variant="link"
        color="error"
        @click="openUpdateModal"
      >
        Update check failed
      </UButton>
    </footer>

    <AppUpdateModal v-model:open="showUpdateModal" />
    <JoinCallModal v-model:open="joinModalOpen" />
    <NodeIdQrModal v-model:open="qrModalOpen" />

  </div>
</template>
