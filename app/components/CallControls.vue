<script setup lang="ts">
// Mic / camera / chat are pressed-state toggles (UToggle → aria-pressed):
// pressed = muted / camera off / chat open. The parent owns the state.
import type { MediaDevice } from "~/composables/useMedia";

import type { DropdownMenuItem } from "@nuxt/ui";

const {
  unreadCount = 0, isMobile = false, isAndroid = false, audioRoute = null, hasBluetooth = false, canInvite = false,
  micLevel = 0, cameras, speakers = [], selectedSpeaker = "", canPickSpeaker = false, canShareConnection, audioMuted,
} = defineProps<{
  audioMuted: boolean;
  videoMuted: boolean;
  chatOpen: boolean;
  canShareConnection: boolean;
  microphones: MediaDevice[];
  cameras: MediaDevice[];
  speakers?: MediaDevice[];
  selectedMic: string;
  selectedCamera: string;
  selectedSpeaker?: string;
  canPickSpeaker?: boolean;
  unreadCount?: number;
  /** Phone/tablet: the camera picker becomes a flip button. */
  isMobile?: boolean;
  /** Android: the mic picker becomes an audio-route (speaker/earpiece/BT) button. */
  isAndroid?: boolean;
  audioRoute?: string | null;
  hasBluetooth?: boolean;
  canInvite?: boolean;
  /** 0..1 input level; drawn as a level strip inside the mic key. */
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
  switchSpeaker: [deviceId: string];
  flipCamera: [];
  setAudioRoute: [route: string];
}>();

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

// Five-step level strip inside the mic key (replaces the old halo).
const micBars = computed(() => (audioMuted ? 0 : Math.round(Math.min(1, Math.max(0, micLevel)) * 5)));

// ── Dock styling ────────────────────────────────────────────────────────────
// A hardware strip: keys sit in recessed wells with printed legends below.
// Keys use the global key theme (app.config); these classes only set the dock
// size: 42px on phones so the dock fits one row at ~360px, 48px from sm up.
const KEY = "relative size-[42px] sm:size-[48px] p-0 justify-center rounded-[6px]";
const END_KEY = "relative h-[42px] w-[50px] sm:h-[48px] sm:w-[64px] p-0 justify-center rounded-[6px]";
const ICON_UI = { leadingIcon: "size-[20px]" };
/** Muted mic / camera off: a red key that doesn't stay sunk. */
const OFF_KEY = "aria-pressed:translate-y-0 aria-pressed:shadow-(--nf-key-danger)";
const CELL = "flex shrink-0 flex-col items-center gap-[5px]";

const MENU_UI = {
  content: "dark min-w-[13rem]",
  group: "p-[6px]",
  item: "px-[12px] py-[11px] text-sm gap-[10px] before:rounded-[4px]",
  itemLeadingIcon: "size-[18px]",
};
const TOOLTIP_UI = { content: "dark" };
</script>

<template>
  <div
    class="flex max-w-full flex-nowrap items-start gap-[3px] rounded-[12px] border border-seam bg-panel p-[6px] pb-[5px] shadow-[0_0_0_1px_#262626,0_18px_40px_-16px_rgba(0,0,0,0.9)] sm:gap-[7px] sm:p-[9px] sm:pb-[7px]"
    role="toolbar"
    aria-label="Call controls"
  >
    <!-- Mic: toggle + attached device picker, in one well -->
    <div :class="CELL">
      <KeyWell role="group" aria-label="Microphone">
        <UTooltip text="Toggle mic" :kbds="['M']" :ui="TOOLTIP_UI">
          <UToggle
            :model-value="audioMuted"
            :icon="audioMuted ? 'i-lucide-mic-off' : 'i-lucide-mic'"
            color="neutral"
            variant="subtle"
            active-color="error"
            active-variant="solid"
            :class="[KEY, OFF_KEY]"
            :ui="ICON_UI"
            aria-label="Mute microphone"
            @update:model-value="emit('toggleAudio')"
          >
            <template #trailing>
              <StatusLed v-if="!audioMuted" color="primary" size="sm" class="absolute top-[5px] left-[5px]" />
              <span v-if="!audioMuted" class="absolute bottom-[5px] left-1/2 flex -translate-x-1/2 gap-[1.5px]" aria-hidden="true">
                <i
                  v-for="i in 5"
                  :key="i"
                  class="h-[2px] w-[3px]"
                  :class="i <= micBars ? 'bg-(--ui-color-primary-400)' : 'bg-white/15'"
                />
              </span>
            </template>
          </UToggle>
        </UTooltip>

        <!-- Mic device picker; on Android the audio-route key replaces it on
             small screens. -->
        <CallDeviceDropdown
          :class="isAndroid ? 'hidden sm:flex' : ''"
          label="MICROPHONE"
          :devices="microphones"
          :selected-id="selectedMic"
          @select="emit('switchMic', $event)"
        />
      </KeyWell>
      <span class="legend" :class="{ 'text-error': audioMuted }">{{ audioMuted ? "Muted" : "Mic" }}</span>
    </div>

    <!-- Camera: toggle + attached device picker (sm+) or flip (phones) -->
    <div :class="CELL">
      <KeyWell role="group" aria-label="Camera">
        <UTooltip text="Toggle camera" :kbds="['V']" :ui="TOOLTIP_UI">
          <UToggle
            :model-value="videoMuted"
            :icon="videoMuted ? 'i-lucide-video-off' : 'i-lucide-video'"
            color="neutral"
            variant="subtle"
            active-color="error"
            active-variant="solid"
            :class="[KEY, OFF_KEY]"
            :ui="ICON_UI"
            aria-label="Turn camera off"
            @update:model-value="emit('toggleVideo')"
          >
            <template #trailing>
              <StatusLed v-if="!videoMuted" color="primary" size="sm" class="absolute top-[5px] left-[5px]" />
            </template>
          </UToggle>
        </UTooltip>

        <CallDeviceDropdown
          v-if="!isMobile"
          label="CAMERA"
          :devices="cameras"
          :selected-id="selectedCamera"
          @select="emit('switchCamera', $event)"
        />
        <UButton
          v-else
          icon="i-lucide-switch-camera"
          color="neutral"
          :class="KEY"
          :ui="ICON_UI"
          aria-label="Flip camera"
          @click="emit('flipCamera')"
        />
      </KeyWell>
      <span class="legend" :class="{ 'text-error': videoMuted }">
        <template v-if="videoMuted">Cam off</template>
        <template v-else-if="isMobile">Cam · Flip</template>
        <template v-else>Cam</template>
      </span>
    </div>

    <!-- Audio route (Android) -->
    <div v-if="isAndroid" :class="CELL">
      <UDropdownMenu :items="routeItems" :content="{ side: 'top', sideOffset: 10 }" :ui="MENU_UI">
        <UButton
          :icon="routeIcon"
          color="neutral"
          :class="KEY"
          :ui="ICON_UI"
          :aria-label="`Audio output: ${routeLabel}`"
        />
      </UDropdownMenu>
      <span class="legend">Out</span>
    </div>

    <!-- Speaker picker (desktop, when setSinkId is supported) -->
    <div v-else-if="canPickSpeaker && speakers.length > 0" :class="[CELL, 'hidden sm:flex']">
      <UPopover :content="{ side: 'top', sideOffset: 10 }" :ui="{ content: 'dark min-w-[15rem] max-w-[20rem]' }">
        <UButton
          icon="i-lucide-volume-2"
          color="neutral"
          :class="KEY"
          :ui="ICON_UI"
          aria-label="Select speaker"
        />
        <template #content="{ close }">
          <div class="p-[6px]">
            <div class="flex items-center gap-2 px-[10px] pt-[8px] pb-[10px]">
              <span class="nf-num" aria-hidden="true">01</span>
              <span class="label text-[9px]">SPEAKER</span>
            </div>
            <button
              v-for="device in speakers"
              :key="device.deviceId"
              type="button"
              class="flex min-h-[40px] w-full items-center gap-[10px] rounded-[4px] px-[10px] py-[8px] text-left text-[13.5px] transition-colors focus-visible:outline-2 focus-visible:outline-primary"
              :class="device.deviceId === selectedSpeaker ? 'bg-well text-highlighted shadow-(--nf-recess)' : 'text-muted hover:bg-white/5 hover:text-default'"
              :aria-current="device.deviceId === selectedSpeaker ? 'true' : undefined"
              @click="emit('switchSpeaker', device.deviceId); close?.()"
            >
              <StatusLed :color="device.deviceId === selectedSpeaker ? 'primary' : 'off'" />
              <span class="truncate">{{ device.label }}</span>
            </button>
          </div>
        </template>
      </UPopover>
      <span class="legend">Out</span>
    </div>

    <!-- Chat toggle -->
    <div :class="CELL">
      <UTooltip text="Toggle chat" :kbds="['C']" :ui="TOOLTIP_UI">
        <div class="relative shrink-0">
          <UToggle
            :model-value="chatOpen"
            icon="i-lucide-message-square"
            color="neutral"
            variant="subtle"
            active-color="primary"
            active-variant="solid"
            :class="KEY"
            :ui="ICON_UI"
            aria-label="Chat"
            @update:model-value="emit('toggleChat')"
          >
            <template #trailing>
              <StatusLed v-if="chatOpen" color="primary" size="sm" class="absolute top-[5px] left-[5px]" />
            </template>
          </UToggle>
          <CountChip
            v-if="unreadCount > 0 && !chatOpen"
            :value="unreadCount"
            :max="9"
            :label="`${unreadCount} unread`"
            class="pointer-events-none absolute -top-[6px] -right-[6px] h-[14px] min-w-[16px] px-[3px] text-[9px]"
          />
        </div>
      </UTooltip>
      <span class="legend" :class="{ 'text-primary': chatOpen }">Chat</span>
    </div>

    <!-- Share connection (sm+; in the overflow menu on phones) -->
    <div :class="[CELL, 'hidden sm:flex']">
      <UTooltip text="Show QR / connection string" :ui="TOOLTIP_UI">
        <UButton
          icon="i-lucide-qr-code"
          color="neutral"
          :class="KEY"
          :ui="ICON_UI"
          aria-label="Show QR / connection string"
          :disabled="!canShareConnection"
          @click="emit('showConnection')"
        />
      </UTooltip>
      <span class="legend">Ticket</span>
    </div>

    <!-- Invite a contact (sm+; in the overflow menu on phones) -->
    <div v-if="canInvite" :class="[CELL, 'hidden sm:flex']">
      <UTooltip text="Invite a contact" :ui="TOOLTIP_UI">
        <UButton
          icon="i-lucide-user-plus"
          color="neutral"
          :class="KEY"
          :ui="ICON_UI"
          aria-label="Invite a contact"
          @click="emit('invite')"
        />
      </UTooltip>
      <span class="legend">Invite</span>
    </div>

    <!-- Overflow (phones only) -->
    <div :class="[CELL, 'sm:hidden']">
      <UDropdownMenu :items="moreItems" :content="{ side: 'top', align: 'end', sideOffset: 10 }" :ui="MENU_UI">
        <UButton
          icon="i-lucide-ellipsis"
          color="neutral"
          :class="KEY"
          :ui="ICON_UI"
          aria-label="More options"
        />
      </UDropdownMenu>
      <span class="legend">More</span>
    </div>

    <div class="mx-[2px] mt-[4px] mb-[15px] hidden w-px shrink-0 self-stretch bg-seam sm:block" aria-hidden="true" />

    <!-- End call -->
    <div :class="CELL">
      <UTooltip text="End call" :ui="TOOLTIP_UI">
        <UButton
          icon="i-lucide-phone-off"
          color="error"
          variant="solid"
          :class="END_KEY"
          :ui="ICON_UI"
          aria-label="End call"
          @click="emit('endCall')"
        />
      </UTooltip>
      <span class="legend">End</span>
    </div>
  </div>
</template>
