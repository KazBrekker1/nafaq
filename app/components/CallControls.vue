<script setup lang="ts">
// Mic / camera / chat are pressed-state toggles (UToggle → aria-pressed):
// pressed = muted / camera off / chat open. The parent owns the state.
import type { MediaDevice } from "~/composables/useMedia";

import type { DropdownMenuItem } from "@nuxt/ui";

const {
  unreadCount = 0, isMobile = false, isAndroid = false, audioRoute = null, hasBluetooth = false, canInvite = false,
  cameras,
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
  speaker: { label: "Speaker", icon: "i-heroicons-speaker-wave" },
  earpiece: { label: "Earpiece", icon: "i-heroicons-device-phone-mobile" },
  bluetooth: { label: "Bluetooth", icon: "i-lucide-bluetooth" },
};

const routeIcon = computed(() => ROUTE_META[audioRoute ?? ""]?.icon ?? "i-heroicons-speaker-wave");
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
</script>

<template>
  <div class="flex max-w-full flex-wrap justify-center items-center gap-3 sm:gap-4">
    <!-- Mic group: toggle + device picker -->
    <UFieldGroup>
      <UTooltip text="Toggle mic" :kbds="['M']">
        <UToggle
          :model-value="audioMuted"
          :icon="audioMuted ? 'i-lucide-mic-off' : 'i-heroicons-microphone'"
          variant="subtle"
          active-color="error"
          active-variant="solid"
          size="xl"
          class="size-[48px]"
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
    </UFieldGroup>

    <!-- Camera group: toggle + device picker -->
    <UFieldGroup>
      <UTooltip text="Toggle camera" :kbds="['V']">
        <UToggle
          :model-value="videoMuted"
          :icon="videoMuted ? 'i-heroicons-video-camera-slash' : 'i-heroicons-video-camera'"
          variant="subtle"
          active-color="error"
          active-variant="solid"
          size="xl"
          class="size-[48px]"
          aria-label="Turn camera off"
          @update:model-value="emit('toggleVideo')"
        />
      </UTooltip>

      <!-- Cam device picker on wider screens; a flip button on phones -->
      <CallDeviceDropdown
        :class="canFlip ? 'hidden sm:flex' : ''"
        label="CAMERA"
        :devices="cameras"
        :selected-id="selectedCamera"
        @select="emit('switchCamera', $event)"
      />
      <UButton
        v-if="canFlip"
        icon="i-heroicons-arrow-path-rounded-square"
        color="neutral"
        variant="subtle"
        size="xl"
        class="size-[48px] sm:hidden"
        aria-label="Flip camera"
        @click="emit('flipCamera')"
      />
    </UFieldGroup>

    <!-- Audio route (Android) -->
    <UDropdownMenu v-if="isAndroid" :items="routeItems" :content="{ side: 'top' }">
      <UButton
        :icon="routeIcon"
        color="neutral"
        variant="subtle"
        size="xl"
        class="size-[48px]"
        :aria-label="`Audio output: ${routeLabel}`"
      />
    </UDropdownMenu>

    <!-- Chat toggle -->
    <UTooltip text="Toggle chat" :kbds="['C']">
      <div class="relative">
        <UToggle
          :model-value="chatOpen"
          icon="i-heroicons-chat-bubble-left"
          variant="subtle"
          active-color="primary"
          active-variant="solid"
          size="xl"
          class="size-[48px]"
          aria-label="Chat"
          @update:model-value="emit('toggleChat')"
        />
        <span v-if="unreadCount > 0 && !chatOpen" class="pointer-events-none absolute -top-1 -right-1 size-3 rounded-full bg-primary" />
      </div>
    </UTooltip>

    <!-- Share connection -->
    <UTooltip text="Show QR / connection string">
      <UButton
        icon="i-heroicons-qr-code"
        color="neutral"
        variant="subtle"
        size="xl"
        class="size-[48px]"
        aria-label="Show QR / connection string"
        :disabled="!canShareConnection"
        @click="emit('showConnection')"
      />
    </UTooltip>

    <!-- Invite a contact -->
    <UTooltip v-if="canInvite" text="Invite a contact">
      <UButton
        icon="i-heroicons-user-plus"
        color="neutral"
        variant="subtle"
        size="xl"
        class="size-[48px]"
        aria-label="Invite a contact"
        @click="emit('invite')"
      />
    </UTooltip>

    <!-- End call -->
    <UTooltip text="End call">
      <UButton
        icon="i-heroicons-phone-x-mark"
        color="error"
        variant="solid"
        size="xl"
        class="size-[60px]"
        aria-label="End call"
        @click="emit('endCall')"
      />
    </UTooltip>
  </div>
</template>
