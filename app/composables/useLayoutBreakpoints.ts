import { breakpointsTailwind, useBreakpoints } from "@vueuse/core";

// Layout tiers (docs/design/nafaq-te-desktop.html, rule 01):
//   < md (768)   phone: header, bottom tab bar, one column
//   md – lg      desktop shell: key rail, lists only
//   ≥ lg (1024)  list and detail side by side
// Prefer Tailwind md:/lg: classes for styling; use these only where the
// markup or behaviour differs (what to mount, what a row click does).
const breakpoints = import.meta.client ? useBreakpoints(breakpointsTailwind) : null;
const desktop = breakpoints?.greaterOrEqual("md");
const wide = breakpoints?.greaterOrEqual("lg");

export function useLayoutBreakpoints() {
  return {
    /** ≥ 768px: key rail instead of the phone header and tab bar. */
    isDesktop: computed(() => desktop?.value ?? false),
    /** ≥ 1024px: Messages and Contacts show list and detail side by side. */
    isWide: computed(() => wide?.value ?? false),
  };
}
