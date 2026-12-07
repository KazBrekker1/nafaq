// TE-01 theme for Nuxt UI. Three depth roles, one per component:
//   raised   (--nf-key):    buttons and toggles; 2px straight-down travel
//   flush    (seams):       cards, header, tab bar
//   recessed (--nf-recess): inputs, selects, tab lists, wells
// Overlays (menus, popovers, modals, toasts) get a seam ring plus one soft
// drop shadow. Tokens live in assets/css/main.css.
//
// Sizes are phone-first: md (the default) is a 44px target on touch screens
// and 40px with a mouse.

const ALL_COLORS = ["primary", "secondary", "success", "info", "warning", "error", "neutral"] as const;

// Raised key: face, 1px dark border, travel shadow; pressed sinks 2px.
const KEY_FACE = [
  "border border-(--nf-key-border) bg-(--nf-key-face) shadow-(--nf-key) ring-0",
  "hover:bg-(--nf-key-face-hover) active:bg-(--nf-key-face-pressed) aria-pressed:bg-(--nf-key-face-pressed) data-[state=open]:bg-(--nf-key-face-pressed)",
  "disabled:bg-(--nf-key-face) aria-disabled:bg-(--nf-key-face)",
].join(" ");

const NO_TRAVEL = [
  "border-transparent shadow-none",
  "active:translate-y-0 active:shadow-none aria-pressed:translate-y-0 aria-pressed:shadow-none",
  "data-[state=open]:translate-y-0 data-[state=open]:shadow-none",
].join(" ");

const OVERLAY = "ring-0 shadow-(--nf-overlay)";

export default defineAppConfig({
  ui: {
    colors: {
      primary: "violet",
      neutral: "neutral",
    },

    button: {
      slots: {
        base: [
          "font-mono font-bold uppercase tracking-[0.14em] rounded-md",
          "border border-(--nf-key-border) shadow-(--nf-key)",
          "active:translate-y-[2px] active:shadow-(--nf-key-pressed)",
          "aria-pressed:translate-y-[2px] aria-pressed:shadow-(--nf-key-pressed)",
          "data-[state=open]:translate-y-[2px] data-[state=open]:shadow-(--nf-key-pressed)",
          "disabled:shadow-none disabled:translate-y-0 aria-disabled:shadow-none aria-disabled:translate-y-0",
          "transition-[translate,box-shadow,background-color,color] duration-75",
          "focus-visible:outline-offset-2",
        ].join(" "),
      },
      variants: {
        size: {
          xs: { base: "h-[32px] px-2.5 text-[10px] gap-1.5", leadingIcon: "size-[14px]", trailingIcon: "size-[14px]" },
          sm: { base: "h-[36px] pointer-coarse:h-[40px] px-3 text-[10px] gap-1.5", leadingIcon: "size-[15px]", trailingIcon: "size-[15px]" },
          md: { base: "h-[44px] pointer-fine:h-[40px] px-3.5 text-[11px] gap-2", leadingIcon: "size-[18px]", trailingIcon: "size-[18px]" },
          lg: { base: "h-[48px] px-4 text-[12px] gap-2", leadingIcon: "size-5", trailingIcon: "size-5" },
          xl: { base: "h-[56px] px-5 text-[13px] gap-2.5", leadingIcon: "size-6", trailingIcon: "size-6" },
        },
      },
      compoundVariants: [
        // One focus ring for every key, readable on any face.
        { color: [...ALL_COLORS], class: "outline-primary focus-visible:outline-2" },
        // subtle / outline / soft: a grey key; the colour only tints the ink.
        { variant: ["subtle", "outline", "soft"], class: KEY_FACE },
        // solid: a coloured key with a matching travel shadow.
        {
          color: "primary",
          variant: "solid",
          class: "border-(--nf-primary-border) shadow-(--nf-key-primary) hover:bg-primary/90 active:bg-primary/85 active:shadow-(--nf-key-primary-pressed) aria-pressed:shadow-(--nf-key-primary-pressed)",
        },
        {
          color: "error",
          variant: "solid",
          class: "text-white bg-(--ui-color-error-500) border-(--nf-danger-border) shadow-(--nf-key-danger) hover:bg-(--ui-color-error-600) active:bg-(--ui-color-error-600) disabled:bg-(--ui-color-error-500) aria-disabled:bg-(--ui-color-error-500)",
        },
        { variant: ["ghost", "link"], class: NO_TRAVEL },
        { variant: "link", class: "h-auto pointer-fine:h-auto pointer-coarse:h-auto px-0" },
        // Icon-only keys are square.
        { size: "xs", square: true, class: "w-[32px] p-0 justify-center" },
        { size: "sm", square: true, class: "w-[36px] pointer-coarse:w-[40px] p-0 justify-center" },
        { size: "md", square: true, class: "w-[44px] pointer-fine:w-[40px] p-0 justify-center" },
        { size: "lg", square: true, class: "w-[48px] p-0 justify-center" },
        { size: "xl", square: true, class: "w-[56px] p-0 justify-center" },
      ],
      defaultVariants: {
        variant: "subtle",
        size: "md",
      },
    },

    badge: {
      slots: {
        base: "font-mono font-bold uppercase tracking-[0.08em] rounded-xs shadow-none",
      },
      defaultVariants: {
        variant: "subtle",
        size: "sm",
      },
    },

    // ── Recessed fields ────────────────────────────────────────────────────
    input: {
      slots: { base: "rounded-sm" },
      variants: {
        variant: {
          outline: "bg-(--nf-field) ring-0 shadow-(--nf-recess)",
          subtle: "bg-(--nf-field) ring-0 shadow-(--nf-recess)",
        },
        size: {
          md: { base: "min-h-[44px] pointer-fine:min-h-[40px] px-3 text-[15px]/5", leading: "ps-3", trailing: "pe-3" },
        },
      },
      compoundVariants: [{ variant: ["outline", "subtle"], class: "focus-visible:ring-1 focus-visible:ring-inset" }],
      defaultVariants: { variant: "subtle", size: "md" },
    },
    textarea: {
      slots: { base: "rounded-sm" },
      variants: {
        variant: {
          outline: "bg-(--nf-field) ring-0 shadow-(--nf-recess)",
          subtle: "bg-(--nf-field) ring-0 shadow-(--nf-recess)",
        },
        size: {
          md: { base: "px-3 py-2.5 text-[15px]/5" },
        },
      },
      compoundVariants: [{ variant: ["outline", "subtle"], class: "focus-visible:ring-1 focus-visible:ring-inset" }],
      defaultVariants: { variant: "subtle", size: "md" },
    },
    select: {
      slots: { base: "rounded-sm", content: OVERLAY },
      variants: {
        variant: {
          outline: "bg-(--nf-field) ring-0 shadow-(--nf-recess)",
          subtle: "bg-(--nf-field) ring-0 shadow-(--nf-recess)",
        },
        size: { md: { base: "min-h-[44px] pointer-fine:min-h-[40px] text-[15px]/5" } },
      },
      defaultVariants: { variant: "subtle", size: "md" },
    },
    selectMenu: {
      slots: { base: "rounded-sm", content: OVERLAY },
      variants: {
        variant: {
          outline: "bg-(--nf-field) ring-0 shadow-(--nf-recess)",
          subtle: "bg-(--nf-field) ring-0 shadow-(--nf-recess)",
        },
        size: { md: { base: "min-h-[44px] pointer-fine:min-h-[40px] text-[15px]/5" } },
      },
      defaultVariants: { variant: "subtle", size: "md" },
    },
    inputMenu: {
      slots: { base: "rounded-sm", content: OVERLAY },
      variants: {
        variant: {
          outline: "bg-(--nf-field) ring-0 shadow-(--nf-recess)",
          subtle: "bg-(--nf-field) ring-0 shadow-(--nf-recess)",
        },
        size: { md: { base: "min-h-[44px] pointer-fine:min-h-[40px] text-[15px]/5" } },
      },
      defaultVariants: { variant: "subtle", size: "md" },
    },
    formField: {
      slots: { label: "label", description: "text-xs", help: "text-xs", error: "text-xs" },
    },

    // ── Segmented control: a recessed well of keys; active = pressed ──────
    tabs: {
      slots: {
        list: "rounded-lg p-[3px] gap-[2px]",
        indicator: "hidden",
        trigger: [
          "font-mono font-bold uppercase tracking-[0.14em] rounded-md",
          "border border-(--nf-key-border) bg-(--nf-key-face) shadow-(--nf-key)",
          "data-[state=active]:translate-y-px data-[state=active]:bg-(--nf-well) data-[state=active]:shadow-(--nf-key-pressed)",
          "transition-[translate,box-shadow,background-color,color] duration-75",
          "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary",
        ].join(" "),
      },
      variants: {
        variant: {
          pill: { list: "bg-(--nf-well) shadow-(--nf-recess)" },
        },
        size: {
          md: { trigger: "h-[38px] pointer-fine:h-[34px] px-3 text-[10px] gap-2", leadingIcon: "size-4" },
        },
      },
      compoundVariants: [
        { color: "primary", variant: "pill", class: { trigger: "data-[state=active]:text-primary" } },
      ],
      defaultVariants: { size: "md" },
    },

    // ── Slide switch: recessed track, key thumb, printed ON / OFF ─────────
    switch: {
      slots: {
        base: [
          "relative rounded-[4px] border-0 bg-(--nf-well) shadow-(--nf-recess) data-[state=unchecked]:bg-(--nf-well)",
          "before:absolute before:top-1/2 before:-translate-y-1/2 before:font-mono before:text-[8px] before:font-extrabold before:leading-none before:tracking-[0.1em]",
          "before:end-[7px] before:text-dimmed before:content-['OFF']",
          "data-[state=checked]:before:content-['ON'] data-[state=checked]:before:start-[8px] data-[state=checked]:before:end-auto data-[state=checked]:before:text-primary",
        ].join(" "),
        thumb: "rounded-[3px] bg-(--nf-key-face) shadow-(--nf-key) ring-0",
      },
      variants: {
        color: {
          primary: { base: "data-[state=checked]:bg-(--nf-well)" },
        },
        size: {
          md: {
            base: "w-[62px] h-[30px]",
            container: "h-[30px]",
            thumb: "ms-[3px] w-[28px] h-[24px] group-active/switch:w-[28px] data-[state=checked]:translate-x-[28px] data-[state=checked]:group-active/switch:translate-x-[28px] data-[state=checked]:rtl:-translate-x-[28px]",
          },
        },
      },
      defaultVariants: { size: "md" },
    },

    toggleGroup: {
      slots: { root: "nf-well" },
    },

    // ── Flush panels ──────────────────────────────────────────────────────
    card: {
      slots: {
        root: "rounded-md ring-0 border border-seam bg-module divide-seam shadow-none",
        header: "py-2.5",
      },
    },
    empty: {
      slots: {
        root: "shadow-none ring-0 border-0",
        title: "font-mono text-[12px] font-bold uppercase tracking-[0.14em]",
        description: "text-[13px] text-muted",
      },
    },
    alert: {
      slots: {
        root: "rounded-md shadow-none",
        title: "font-mono text-[11px] font-bold uppercase tracking-[0.14em]",
        description: "text-[13px]",
      },
    },

    // ── Overlays: seam ring plus one soft drop shadow ─────────────────────
    modal: {
      slots: {
        content: "divide-seam",
        header: "bg-panel min-h-[56px] py-3",
        title: "font-mono text-[12px] font-bold uppercase tracking-[0.18em] text-highlighted",
        description: "text-[13px] text-muted",
        footer: "bg-panel",
      },
      compoundVariants: [
        { fullscreen: false, class: { content: `rounded-lg ${OVERLAY}` } },
      ],
    },
    dropdownMenu: {
      slots: {
        content: `rounded-md bg-panel ${OVERLAY}`,
        item: "min-h-[40px] pointer-fine:min-h-[34px] text-[14px]",
        label: "label",
      },
    },
    contextMenu: {
      slots: { content: `rounded-md bg-panel ${OVERLAY}` },
    },
    popover: {
      slots: { content: `rounded-md bg-panel ${OVERLAY}` },
    },
    tooltip: {
      slots: { content: "rounded-sm bg-panel ring-0 shadow-(--nf-overlay) font-mono text-[10px] uppercase tracking-[0.12em]" },
    },
    toast: {
      slots: {
        root: `rounded-md bg-panel ${OVERLAY}`,
        title: "font-mono text-[11px] font-bold uppercase tracking-[0.14em]",
        description: "text-[13px]",
      },
    },
    drawer: {
      slots: { content: `bg-panel ${OVERLAY}` },
    },
    slideover: {
      slots: { content: `bg-panel ${OVERLAY}` },
    },
  },
});
