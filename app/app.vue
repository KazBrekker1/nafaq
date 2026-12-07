<template>
  <UApp>
    <div class="h-dvh flex flex-col">
      <!-- Slim panel header: wordmark left, page index right. -->
      <header
        v-if="showNav"
        class="shrink-0 border-b border-seam bg-panel"
        style="padding-top: env(safe-area-inset-top, 0px);"
      >
        <div class="mx-auto flex h-[52px] max-w-2xl items-center justify-between px-4 md:border-x md:border-seam">
          <div class="flex items-center gap-2.5">
            <AppLogo :size="20" />
            <span class="text-[14px] font-black tracking-[0.36em] text-highlighted">NAFAQ</span>
          </div>
          <div v-if="currentTab" class="flex items-center gap-2">
            <h1 class="label">{{ currentTab.label }}</h1>
            <span class="nf-num" aria-hidden="true">{{ currentTab.index }}</span>
          </div>
        </div>
      </header>
      <!-- Insets live here, once: the header takes the top one, the tab bar
           the bottom one. Pages under the nav add none of their own; the
           full-screen pages (/call, /dm) handle both themselves. Wide screens
           show a chassis around the centred content column. -->
      <main class="flex-1 min-h-0 overflow-y-auto md:bg-chassis">
        <NuxtPage />
      </main>
      <TabBar v-if="showNav" />
    </div>

    <IdentityRecoveryModal v-if="identityStatus === 'needs_recovery'" />

    <!-- The Transition must wrap the v-if for enter/leave to run. -->
    <Transition name="slide-down">
      <IncomingCallBanner
        v-if="state === 'ringing' && incomingInvite"
        :caller-name="contactName(incomingInvite.peerId)"
        @accept="acceptInvite"
        @decline="declineInvite"
      />
    </Transition>
  </UApp>
</template>

<script setup lang="ts">
import { navTabFor } from "~/utils/navTabs";

const route = useRoute();
const currentTab = computed(() => navTabFor(route.path));
const showNav = computed(() => {
  const path = route.path;
  return path !== '/call' && !path.startsWith('/dm/');
});

const { state, incomingInvite, missedCall, acceptInvite, declineInvite } = useCall();
const { displayName: contactName } = useContacts();
const { identityStatus, setAppForeground } = useNodeRuntime();
const toast = useToast();

// Mobile backgrounding pauses presence gossip in the backend.
function onVisibilityChange() {
  void setAppForeground(!document.hidden);
}
useEventListener(document, "visibilitychange", onVisibilityChange);
onMounted(() => {
  if (document.hidden) onVisibilityChange();
});

watch(missedCall, (missed) => {
  if (missed) {
    toast.add({ title: `Missed call from ${missed.callerName}`, icon: "i-heroicons-phone-x-mark", duration: 4000 });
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
