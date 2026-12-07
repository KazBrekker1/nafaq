<script setup lang="ts">
export interface SettingSelectOption {
  value: string;
  label: string;
}

defineProps<{
  label: string;
  options: SettingSelectOption[];
  // When set, rendered as an empty-value first option (e.g. "— Default —").
  placeholder?: string;
  /** Icon printed at the start of the selector. */
  icon?: string;
}>();
const model = defineModel<string>({ required: true });
const selectId = useId();
</script>

<template>
  <div>
    <label :for="selectId" class="label mb-2 block">{{ label }}</label>
    <!-- Native select (the OS picker is the best one on phones) dressed as a
         recessed selector with a chevron key. -->
    <div class="relative flex h-[44px] items-center rounded-sm bg-field shadow-(--nf-recess) focus-within:ring-1 focus-within:ring-primary">
      <UIcon v-if="icon" :name="icon" class="pointer-events-none absolute left-3 size-4 text-muted" />
      <select
        :id="selectId"
        v-model="model"
        class="h-full w-full cursor-pointer appearance-none truncate bg-transparent pr-12 text-[14px] text-default outline-none"
        :class="icon ? 'pl-9' : 'pl-3'"
      >
        <option v-if="placeholder !== undefined" value="">{{ placeholder }}</option>
        <option v-for="opt in options" :key="opt.value" :value="opt.value">
          {{ opt.label }}
        </option>
      </select>
      <span
        class="nf-key pointer-events-none absolute right-[6px] flex size-[30px] items-center justify-center rounded-[4px] text-toned"
        aria-hidden="true"
      >
        <UIcon name="i-lucide-chevron-down" class="size-[14px]" />
      </span>
    </div>
  </div>
</template>
