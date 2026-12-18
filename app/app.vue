<template>
  <UApp>
    <!-- Phones: header, page, bottom tab bar (a column). From md: the key
         rail beside the page (a row); header and tab bar are hidden. -->
    <div class="h-dvh flex flex-col md:flex-row">
      <!-- Slim panel header: wordmark left, page index right. -->
      <header
        v-if="showNav"
        class="shrink-0 border-b border-seam bg-panel md:hidden"
        style="padding-top: env(safe-area-inset-top, 0px);"
      >
        <div class="mx-auto flex h-[52px] max-w-2xl items-center justify-between px-4">
          <div class="flex items-center gap-2.5">
            <!-- The mark carries the relay state (compact at 20px). -->
            <NafaqMark :state="relayMark" :size="20" instant-on-mount />
            <span class="text-[14px] font-black tracking-[0.36em] text-highlighted">NAFAQ</span>
          </div>
          <div v-if="currentTab" class="flex items-center gap-2">
            <h1 class="label">{{ currentTab.label }}</h1>
            <span class="nf-num" aria-hidden="true">{{ currentTab.index }}</span>
          </div>
        </div>
      </header>
      <AppRail />
      <!-- Insets live here, once. Phones: the header takes the top one, the
           tab bar the bottom one. Desktop: the rail takes the left one and
           safe-area-pane the rest. Pages under the nav add none of their
           own; the full-screen pages (/call, /dm) handle theirs themselves. -->
      <main class="flex-1 min-h-0 min-w-0 overflow-y-auto" :class="{ 'safe-area-pane': showNav }">
        <NuxtPage />
      </main>
      <TabBar v-if="showNav" class="md:hidden" />
    </div>

    <IdentityRecoveryModal v-if="identityStatus === 'needs_recovery'" />

    <!-- The Transition must wrap the v-if for enter/leave to run. -->
    <Transition name="slide-down">
      <IncomingCallBanner
        v-if="state === 'ringing' && incomingInvite"
        :caller-name="contactName(incomingInvite.peerId)"
        @accept="acceptInvite({ video: true })"
        @accept-audio="acceptInvite({ video: false })"
        @decline="declineInvite"
      />
    </Transition>
  </UApp>
</template>

<script setup lang="ts">
import { navTabFor } from "~/utils/navTabs";
import { relayMarkState } from "~/utils/nafaqMark";
import { parsePendingNotificationTap, type NafaqAndroidNav } from "~/utils/androidBridge";

const route = useRoute();
const currentTab = computed(() => navTabFor(route.path));
// The phone header and tab bar (and, from md, the pane insets). /call,
// /dm/* and /group/* are full-screen on phones; from md the rail stays on every route.
const showNav = computed(() => {
  const path = route.path;
  return path !== "/call" && !path.startsWith("/dm/") && !path.startsWith("/group/");
});

const { state, incomingInvite, missedCall, acceptInvite, declineInvite } = useCall();
const { displayName: contactName } = useContacts();
const { identityStatus, setAppForeground, relayStatus, nodeId } = useNodeRuntime();
const relayMark = computed(() => relayMarkState(relayStatus.value, !!nodeId.value));
const toast = useToast();

const { settings, save: saveSettings, ensureLoaded } = useSettings();
const colorMode = useColorMode();
const os = currentOs();

watch(() => settings.value.theme, (theme) => {
  if (theme === "system" || theme === "light" || theme === "dark") {
    colorMode.preference = theme;
  }
}, { immediate: true });

function handleAndroidNotificationTap(peerId: string, kind: "dm" | "call") {
  if (!peerId) return;
  androidBridge()?.consumePendingNotificationTap?.();
  if (kind === "dm") {
    void navigateTo(`/dm/${peerId}`);
  } else if (kind === "call" && route.path !== "/call") {
    void navigateTo(`/dm/${peerId}`);
  }
}

// Backgrounding pauses presence gossip in the backend, unless the tray
// (desktop) or the foreground service (Android) keeps the node alive.
function syncForeground() {
  void setAppForeground(shouldStayForeground({
    hidden: document.hidden,
    os,
    runInBackground: settings.value.runInBackground,
    androidServiceRunning: androidBridge()?.isBackgroundServiceRunning() ?? false,
  }));
}
watch(() => settings.value.runInBackground, syncForeground);

// Android: the service's notification has a Stop action. If it was used while
// we were away, the setting follows on return. Only after leaving the app, so
// a service still starting up isn't mistaken for a stopped one.
let leftApp = false;
function reconcileAndroidService() {
  if (!leftApp) return;
  leftApp = false;
  const bridge = androidBridge();
  if (bridge && settings.value.runInBackground && !bridge.isBackgroundServiceRunning()) {
    void saveSettings({ runInBackground: false });
  }
}

useEventListener(document, "visibilitychange", () => {
  if (document.hidden) leftApp = true;
  else reconcileAndroidService();
  syncForeground();
});

onMounted(async () => {
  const bridge = androidBridge();
  if (typeof window !== "undefined") {
    (window as unknown as { __NAFAQ_ANDROID_NAV__?: NafaqAndroidNav }).__NAFAQ_ANDROID_NAV__ = {
      onNotificationTap: handleAndroidNotificationTap,
    };
  }
  const pendingTap = parsePendingNotificationTap(bridge?.consumePendingNotificationTap?.());
  if (pendingTap) {
    handleAndroidNotificationTap(pendingTap.peerId, pendingTap.kind);
  }
  await ensureLoaded();
  if (bridge && settings.value.runInBackground && !bridge.isBackgroundServiceRunning()) {
    bridge.startBackgroundService();
  }
  syncForeground();
});

watch(missedCall, (missed) => {
  if (missed) {
    toast.add({ title: `Missed call from ${missed.callerName}`, icon: "i-lucide-phone-missed", duration: 4000 });
  }
});
</script>

<style scoped>
.slide-down-enter-active,
.slide-down-leave-active {
  transition: transform 0.3s ease, opacity 0.3s ease;
}
.slide-down-enter-from,
.slide-down-leave-to {
  transform: translateY(-100%);
  opacity: 0;
}
</style>
