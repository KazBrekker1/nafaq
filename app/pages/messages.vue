<script setup lang="ts">
// Phones and md: the conversation list. From lg: the list column beside an
// empty main pane; picking a row opens /dm/<id>, which renders the same
// list column beside the chat.
const { isWide } = useLayoutBreakpoints();
</script>

<template>
  <div class="mx-auto min-h-full max-w-2xl bg-default pb-6 md:max-w-none lg:grid lg:h-full lg:min-h-0 lg:grid-cols-[320px_minmax(0,1fr)] lg:pb-0">
    <section class="lg:flex lg:min-h-0 lg:flex-col lg:border-r lg:border-seam">
      <PaneHeader index="03" label="Messages" />
      <ConversationList />
    </section>

    <section
      v-if="isWide"
      class="nf-dotgrid hidden flex-col items-center justify-center gap-[18px] px-6 text-center lg:flex"
      aria-label="No chat open"
    >
      <LcdReadout class="flex flex-col items-center gap-3 px-[22px] py-4">
        <UIcon name="i-lucide-messages-square" class="size-7" />
        <span class="text-[11px] leading-none font-bold tracking-[0.24em]">NO CHAT OPEN</span>
      </LcdReadout>
      <p class="max-w-[300px] text-[14px] text-muted">Pick a conversation from the list.</p>
    </section>
  </div>
</template>
