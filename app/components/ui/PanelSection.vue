<script setup lang="ts">
// A numbered module: "01 ─ LABEL ┄┄┄┄ META", then its content. A primary
// (violet) index chip marks the module that needs action. Numbers are stable
// per screen, so 04 stays 04 even when 03 is hidden.
const {
  index, label, meta, count, priority = false, as = "section", headerClass,
} = defineProps<{
  index: number | string;
  label: string;
  /** Small mono readout on the right of the rule. */
  meta?: string;
  /** Mini LCD count chip on the right of the rule. */
  count?: number;
  /** Violet index chip + label: this module needs attention. */
  priority?: boolean;
  as?: string;
  headerClass?: string;
}>();

const headingId = useId();
const indexText = computed(() => (typeof index === "number" ? String(index).padStart(2, "0") : index));
</script>

<template>
  <component :is="as" :aria-labelledby="headingId">
    <div class="mb-2.5 flex min-h-[16px] items-center gap-2" :class="headerClass">
      <span class="nf-num" :class="{ 'nf-num--primary': priority }" aria-hidden="true">{{ indexText }}</span>
      <h2 :id="headingId" class="label" :class="{ 'text-primary': priority }">{{ label }}</h2>
      <span class="nf-rule" aria-hidden="true" />
      <slot name="meta">
        <span v-if="meta" class="font-mono text-[10px] font-bold uppercase tracking-[0.1em] text-dimmed">{{ meta }}</span>
        <CountChip v-if="count !== undefined" :value="count" />
      </slot>
    </div>
    <slot />
  </component>
</template>
