<script setup lang="ts">
import type { LedColor } from "~/components/ui/StatusLed.vue";
import type { RelayStatus } from "~/composables/useNodeRuntime";
import { navSectionFor, RAIL_TABS } from "~/utils/navTabs";
import { relayMarkState } from "~/utils/nafaqMark";
import { relayHost } from "~/utils/format";

// Desktop key rail (md+), replacing the phone header and bottom tab bar:
// logo, the four section keys (the current one sits pressed) and the relay
// readout at the foot. Shown on every route, /call and /dm included, so a
// call never traps the user; no key is lit during a call.
const route = useRoute();
const { totalUnread: unread } = useDM();
const { state: callState, relayStatus, nodeId } = useCall();
const { relayUrl, isCustomRelay } = useNodeRuntime();

const activeTo = computed(() => navSectionFor(route.path)?.to);

const RELAY: Record<RelayStatus, { led: LedColor; blink: boolean }> = {
  starting: { led: "primary", blink: true },
  connecting: { led: "primary", blink: true },
  online: { led: "success", blink: false },
  degraded: { led: "warning", blink: true },
  offline: { led: "error", blink: false },
};
const relay = computed(() => RELAY[relayStatus.value]);
// The rail logo carries the relay state (compact at 28px); the readout at
// the foot keeps the words.
const relayMark = computed(() => relayMarkState(relayStatus.value, !!nodeId.value));

// ── Leaving a call ────────────────────────────────────────
// Leaving /call ends the call (its route guard hangs up). A rail key is easy
// to hit by accident, so ask first; Leave then navigates and the guard does
// the rest.
const pendingTo = ref<string | null>(null);
const confirmOpen = computed({
  get: () => pendingTo.value !== null,
  set: (open: boolean) => { if (!open) pendingTo.value = null; },
});

function callActive() {
  return route.path === "/call" && callState.value !== "idle" && callState.value !== "ringing";
}

function onKey(event: MouseEvent, to: string, navigate: (e?: MouseEvent) => unknown) {
  if (callActive()) {
    event.preventDefault();
    pendingTo.value = to;
    return;
  }
  void navigate(event);
}

function leaveCall() {
  const to = pendingTo.value;
  pendingTo.value = null;
  if (to) void navigateTo(to);
}

// The call ended (or the page changed) while the prompt was up: nothing to confirm.
watch([callState, () => route.path], () => {
  if (pendingTo.value && !callActive()) pendingTo.value = null;
});
</script>

<template>
  <nav
    aria-label="Sections"
    class="hidden w-[calc(72px+env(safe-area-inset-left,0px))] shrink-0 flex-col items-center gap-1.5 overflow-y-auto border-r border-seam bg-panel md:flex"
    style="padding: calc(12px + env(safe-area-inset-top, 0px)) 0 calc(10px + env(safe-area-inset-bottom, 0px)) env(safe-area-inset-left, 0px);"
  >
    <NafaqMark :state="relayMark" :size="28" instant-on-mount />
    <span class="mt-2 mb-1.5 h-px w-10 shrink-0 bg-seam" aria-hidden="true" />

    <NuxtLink
      v-for="tab in RAIL_TABS"
      :key="tab.to"
      v-slot="{ href, navigate }"
      :to="tab.to"
      custom
    >
      <a
        :href="href ?? undefined"
        class="relative flex h-[58px] w-[60px] shrink-0 flex-col items-center justify-center gap-[7px] rounded-[5px] transition-colors focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-primary"
        :class="activeTo === tab.to
          ? 'bg-well text-primary shadow-(--nf-recess) dark:text-lcd-ink'
          : 'text-dimmed hover:bg-(--nf-row-hover) hover:text-toned'"
        :aria-current="activeTo === tab.to ? 'page' : undefined"
        @click="onKey($event, tab.to, navigate)"
      >
        <StatusLed :color="activeTo === tab.to ? 'primary' : 'off'" size="sm" class="absolute top-[6px] left-[6px]" />
        <UIcon :name="tab.icon" class="size-5" />
        <span class="font-mono text-[8px] leading-none font-bold uppercase tracking-[0.1em]">{{ tab.label }}</span>
        <CountChip
          v-if="tab.to === '/messages' && unread > 0"
          :value="unread"
          :label="`${unread} unread`"
          class="absolute top-[6px] right-[4px] h-[13px] min-w-[18px] px-[3px] text-[8.5px]"
        />
      </a>
    </NuxtLink>

    <span class="flex-1" />

    <!-- Relay readout: hidden on very short windows so the keys keep room. -->
    <LcdReadout
      :bezel="false"
      class="flex w-[60px] shrink-0 flex-col items-center gap-1.5 px-0.5 pt-2 pb-[7px] text-[7.5px] leading-none font-bold tracking-[0.1em] [@media(max-height:420px)]:hidden"
      :title="`${isCustomRelay ? 'Own relay' : 'Relay'} ${relayStatus} · ${relayHost(relayUrl)}`"
    >
      <span class="flex items-center gap-[5px]">
        <StatusLed :color="relay.led" :blink="relay.blink" size="sm" />
        <span class="text-lcd-dim">{{ isCustomRelay ? "OWN" : "RELAY" }}</span>
      </span>
      <span class="uppercase">{{ relayStatus }}</span>
    </LcdReadout>
  </nav>

  <UModal
    v-model:open="confirmOpen"
    title="Leave the call?"
    description="Leaving this screen ends the call."
    :ui="{ content: 'md:max-w-[400px]' }"
  >
    <template #footer>
      <div class="flex w-full gap-2">
        <UButton label="Stay" color="neutral" class="flex-1" block @click="() => { pendingTo = null }" />
        <UButton
          label="Leave"
          icon="i-lucide-phone-off"
          color="error"
          variant="solid"
          class="flex-1"
          block
          @click="leaveCall"
        />
      </div>
    </template>
  </UModal>
</template>
