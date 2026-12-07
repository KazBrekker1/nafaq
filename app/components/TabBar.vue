<script setup lang="ts">
import { NAV_TABS } from "~/utils/navTabs";

// Bottom key row: four keys with an LED, a printed index and an icon; the
// active key sits pressed. Hidden on /dm/* and /call (see app.vue), so exact
// path matches suffice.
const route = useRoute();
const { totalUnread: unread } = useDM();

function isActive(to: string) {
  return route.path === to;
}
</script>

<template>
  <nav
    aria-label="Main"
    class="z-50 shrink-0 border-t border-seam bg-panel"
    style="padding-bottom: env(safe-area-inset-bottom, 0px);"
  >
    <div class="mx-auto grid max-w-2xl grid-cols-4 md:border-x md:border-seam">
      <NuxtLink
        v-for="(tab, idx) in NAV_TABS"
        :key="tab.to"
        :to="tab.to"
        class="relative flex h-[62px] flex-col items-center justify-center gap-1.5 transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-primary"
        :class="[
          idx > 0 ? 'border-l border-seam-soft' : '',
          isActive(tab.to)
            ? 'bg-well text-primary shadow-(--nf-key-pressed) dark:text-lcd-ink'
            : 'text-dimmed hover:text-default',
        ]"
        :aria-current="isActive(tab.to) ? 'page' : undefined"
      >
        <StatusLed :color="isActive(tab.to) ? 'primary' : 'off'" size="sm" class="absolute top-[9px] left-[10px]" />
        <span class="absolute top-2 right-[9px] font-mono text-[8px] font-bold tracking-[0.08em] text-dimmed" aria-hidden="true">
          {{ tab.index }}
        </span>
        <UIcon :name="tab.icon" class="size-5" />
        <span class="font-mono text-[9px] font-bold uppercase tracking-[0.14em]">{{ tab.label }}</span>
        <CountChip
          v-if="tab.to === '/messages' && unread > 0"
          :value="unread"
          :label="`${unread} unread`"
          class="absolute top-[9px] left-[calc(50%+4px)] h-[14px] min-w-[20px] text-[9px]"
        />
      </NuxtLink>
    </div>
  </nav>
</template>
