<script setup lang="ts">
// Mic / camera / chat are pressed-state toggles (UToggle → aria-pressed):
// pressed = muted / camera off / chat open. The parent owns the state.
import type { MediaDevice } from "~/composables/useMedia";

import type { DropdownMenuItem } from "@nuxt/ui";

const {
  unreadCount = 0, isMobile = false, isAndroid = false, audioRoute = null, hasBluetooth = false, canInvite = false,
  micLevel = 0, cameras, canShareConnection, audioMuted,
} = defineProps<{
  audioMuted: boolean;
  videoMuted: boolean;
  chatOpen: boolean;
  canShareConnection: boolean;
  microphones: MediaDevice[];
  cameras: MediaDevice[];
  selectedMic: string;
  selectedCamera: string;
  unreadCount?: number;
  /** Phone/tablet: the camera picker becomes a flip button. */
  isMobile?: boolean;
  /** Android: the mic picker becomes an audio-route (speaker/earpiece/BT) button. */
  isAndroid?: boolean;
  audioRoute?: string | null;
  hasBluetooth?: boolean;
  canInvite?: boolean;
  /** 0..1 input level; drawn as a halo around the mic button. */
  micLevel?: number;
}>();

const emit = defineEmits<{
  toggleAudio: [];
  toggleVideo: [];
  toggleChat: [];
  showConnection: [];
  invite: [];
  endCall: [];
  switchMic: [deviceId: string];
  switchCamera: [deviceId: string];
  flipCamera: [];
  setAudioRoute: [route: string];
}>();

const canFlip = computed(() => isMobile || cameras.length >= 2);

const ROUTE_META: Record<string, { label: string; icon: string }> = {
  speaker: { label: "Speaker", icon: "i-lucide-volume-2" },
  earpiece: { label: "Earpiece", icon: "i-lucide-smartphone" },
  bluetooth: { label: "Bluetooth", icon: "i-lucide-bluetooth" },
};

const routeIcon = computed(() => ROUTE_META[audioRoute ?? ""]?.icon ?? "i-lucide-volume-2");
const routeLabel = computed(() => ROUTE_META[audioRoute ?? ""]?.label ?? "Audio output");

const routeItems = computed<DropdownMenuItem[]>(() =>
  (["speaker", "earpiece", ...(hasBluetooth ? ["bluetooth"] : [])] as const).map(route => ({
    label: ROUTE_META[route]!.label,
    icon: ROUTE_META[route]!.icon,
    type: "checkbox" as const,
    checked: audioRoute === route,
    onSelect: () => emit("setAudioRoute", route),
  })),
);

// Phones: QR + invite collapse into this overflow menu so the dock stays on
// one row at ~360px.
const moreItems = computed<DropdownMenuItem[]>(() => [
  {
    label: "Show QR / connection string",
    icon: "i-lucide-qr-code",
    disabled: !canShareConnection,
    onSelect: () => emit("showConnection"),
  },
  ...(canInvite
    ? [{ label: "Invite a contact", icon: "i-lucide-user-plus", onSelect: () => emit("invite") }]
    : []),
]);

// Speaking halo around the mic toggle (inline so it tracks the meter cheaply).
const micHalo = computed(() => {
  if (audioMuted || micLevel <= 0.02) return undefined;
  const spread = Math.min(1, micLevel) * 5;
  return { boxShadow: `0 0 0 ${spread.toFixed(1)}px color-mix(in oklab, var(--ui-primary) 55%, transparent)` };
});

// ── Dock styling ────────────────────────────────────────────────────────────
// Every control is variant="ghost" so the global brutalist hard shadow /
// translate never applies (app.config ghost compound variant), and the
// classes below fully own colour + shape. One size: 44px phones, 48px sm+.
const BTN_BASE = [
  "relative shrink-0 justify-center rounded-full p-0",
  "shadow-none hover:shadow-none active:shadow-none",
  "hover:translate-x-0 hover:translate-y-0 active:translate-x-0 active:translate-y-0 active:scale-95",
  "transition-[background-color,color,scale,box-shadow] duration-150",
  "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary",
  "disabled:opacity-40 hover:disabled:bg-white/10",
].join(" ");
const BTN = `${BTN_BASE} size-[44px] sm:size-[48px]`;
/** Hang-up: same height, a wider pill on sm+. */
const BTN_HANGUP = `${BTN_BASE} h-[44px] w-[44px] sm:h-[48px] sm:w-[64px] bg-red-600 text-white hover:bg-red-500 active:bg-red-500`;
/** Stand-alone neutral circle. */
const BTN_NEUTRAL = `${BTN} bg-white/10 text-highlighted hover:bg-white/20 active:bg-white/20`;
/** Circle inside a split pill (the pill provides the resting background). */
const BTN_IN_PILL = `${BTN} bg-transparent text-highlighted hover:bg-white/10 active:bg-white/15`;
/** Muted mic / camera off. */
const BTN_OFF = `${BTN} bg-red-500 text-white hover:bg-red-400 active:bg-red-400`;
/** Chat open. */
const BTN_PRIMARY = `${BTN} bg-primary text-inverted hover:bg-primary/85 active:bg-primary/85`;
const ICON_UI = { leadingIcon: "size-[20px]" };

const PILL = "flex shrink-0 items-center rounded-full bg-white/10";

const MENU_UI = {
  content: "dark min-w-[13rem] rounded-[14px] bg-neutral-900/95 ring-white/10 backdrop-blur-xl shadow-[0_16px_48px_-12px_rgba(0,0,0,0.85)]",
  group: "p-[6px]",
  item: "px-[12px] py-[11px] text-sm gap-[10px] before:rounded-[8px]",
  itemLeadingIcon: "size-[18px]",
};
const TOOLTIP_UI = {
  content: "dark rounded-[8px] bg-neutral-800 ring-white/10 shadow-[0_6px_20px_-6px_rgba(0,0,0,0.8)]",
};
</script>

<template>
  <div
    class="flex max-w-full flex-nowrap items-center gap-[4px] rounded-full border border-white/10 bg-neutral-900/70 p-[5px] shadow-[0_12px_40px_-12px_rgba(0,0,0,0.9)] backdrop-blur-xl backdrop-saturate-150 sm:gap-[8px] sm:p-[8px]"
    role="toolbar"
    aria-label="Call controls"
  >
    <!-- Mic: toggle + attached device picker (split pill) -->
    <div :class="PILL" role="group" aria-label="Microphone">
      <UTooltip text="Toggle mic" :kbds="['M']" :ui="TOOLTIP_UI">
        <UToggle
          :model-value="audioMuted"
          :icon="audioMuted ? 'i-lucide-mic-off' : 'i-lucide-mic'"
          color="neutral"
          variant="ghost"
          active-color="neutral"
          active-variant="ghost"
          size="xl"
          :class="audioMuted ? BTN_OFF : BTN_IN_PILL"
          :style="micHalo"
          :ui="ICON_UI"
          aria-label="Mute microphone"
          @update:model-value="emit('toggleAudio')"
        />
      </UTooltip>

      <!-- Mic device picker; on Android the audio-route button replaces it on
           small screens. -->
      <CallDeviceDropdown
        :class="isAndroid ? 'hidden sm:flex' : ''"
        label="MICROPHONE"
        :devices="microphones"
        :selected-id="selectedMic"
        @select="emit('switchMic', $event)"
      />
    </div>

    <!-- Camera: toggle + attached device picker (sm+) or flip (phones) -->
    <div :class="PILL" role="group" aria-label="Camera">
      <UTooltip text="Toggle camera" :kbds="['V']" :ui="TOOLTIP_UI">
        <UToggle
          :model-value="videoMuted"
          :icon="videoMuted ? 'i-lucide-video-off' : 'i-lucide-video'"
          color="neutral"
          variant="ghost"
          active-color="neutral"
          active-variant="ghost"
          size="xl"
          :class="videoMuted ? BTN_OFF : BTN_IN_PILL"
          :ui="ICON_UI"
          aria-label="Turn camera off"
          @update:model-value="emit('toggleVideo')"
        />
      </UTooltip>

      <CallDeviceDropdown
        :class="canFlip ? 'hidden sm:flex' : ''"
        label="CAMERA"
        :devices="cameras"
        :selected-id="selectedCamera"
        @select="emit('switchCamera', $event)"
      />
      <UButton
        v-if="canFlip"
        icon="i-lucide-switch-camera"
        color="neutral"
        variant="ghost"
        size="xl"
        :class="[BTN_IN_PILL, 'sm:hidden']"
        :ui="ICON_UI"
        aria-label="Flip camera"
        @click="emit('flipCamera')"
      />
    </div>

    <!-- Audio route (Android) -->
    <UDropdownMenu v-if="isAndroid" :items="routeItems" :content="{ side: 'top', sideOffset: 10 }" :ui="MENU_UI">
      <UButton
        :icon="routeIcon"
        color="neutral"
        variant="ghost"
        size="xl"
        :class="BTN_NEUTRAL"
        :ui="ICON_UI"
        :aria-label="`Audio output: ${routeLabel}`"
      />
    </UDropdownMenu>

    <!-- Chat toggle -->
    <UTooltip text="Toggle chat" :kbds="['C']" :ui="TOOLTIP_UI">
      <div class="relative shrink-0">
        <UToggle
          :model-value="chatOpen"
          icon="i-lucide-message-square"
          color="neutral"
          variant="ghost"
          active-color="neutral"
          active-variant="ghost"
          size="xl"
          :class="chatOpen ? BTN_PRIMARY : BTN_NEUTRAL"
          :ui="ICON_UI"
          aria-label="Chat"
          @update:model-value="emit('toggleChat')"
        />
        <span
          v-if="unreadCount > 0 && !chatOpen"
          class="pointer-events-none absolute top-[3px] right-[3px] size-[11px] rounded-full bg-primary ring-[2.5px] ring-neutral-900"
          aria-hidden="true"
        />
      </div>
    </UTooltip>

    <!-- Share connection (sm+; in the overflow menu on phones) -->
    <UTooltip text="Show QR / connection string" :ui="TOOLTIP_UI">
      <UButton
        icon="i-lucide-qr-code"
        color="neutral"
        variant="ghost"
        size="xl"
        :class="[BTN_NEUTRAL, 'hidden sm:inline-flex']"
        :ui="ICON_UI"
        aria-label="Show QR / connection string"
        :disabled="!canShareConnection"
        @click="emit('showConnection')"
      />
    </UTooltip>

    <!-- Invite a contact (sm+; in the overflow menu on phones) -->
    <UTooltip v-if="canInvite" text="Invite a contact" :ui="TOOLTIP_UI">
      <UButton
        icon="i-lucide-user-plus"
        color="neutral"
        variant="ghost"
        size="xl"
        :class="[BTN_NEUTRAL, 'hidden sm:inline-flex']"
        :ui="ICON_UI"
        aria-label="Invite a contact"
        @click="emit('invite')"
      />
    </UTooltip>

    <!-- Overflow (phones only) -->
    <UDropdownMenu :items="moreItems" :content="{ side: 'top', align: 'end', sideOffset: 10 }" :ui="MENU_UI">
      <UButton
        icon="i-lucide-ellipsis"
        color="neutral"
        variant="ghost"
        size="xl"
        :class="[BTN_NEUTRAL, 'sm:hidden']"
        :ui="ICON_UI"
        aria-label="More options"
      />
    </UDropdownMenu>

    <div class="mx-[2px] hidden h-[24px] w-px shrink-0 bg-white/15 sm:block" aria-hidden="true" />

    <!-- End call -->
    <UTooltip text="End call" :ui="TOOLTIP_UI">
      <UButton
        icon="i-lucide-phone-off"
        color="neutral"
        variant="ghost"
        size="xl"
        :class="BTN_HANGUP"
        :ui="ICON_UI"
        aria-label="End call"
        @click="emit('endCall')"
      />
    </UTooltip>
  </div>
</template>
