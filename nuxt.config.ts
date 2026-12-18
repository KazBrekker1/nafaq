const rawBaseUrl = process.env.NUXT_APP_BASE_URL || "/";
const basePrefix = rawBaseUrl.endsWith("/") ? rawBaseUrl : `${rawBaseUrl}/`;

export default defineNuxtConfig({
  ssr: false,
  modules: ["@nuxt/ui", "@vueuse/nuxt"],
  devtools: { enabled: false },
  compatibilityDate: "2026-11-01",

  runtimeConfig: {
    public: {
      appVersion: process.env.npm_package_version || "0.0.0",
    },
  },

  app: {
    head: {
      title: "Nafaq",
      // maximum-scale stops iOS zooming into text fields under 16px.
      viewport: "width=device-width, initial-scale=1, maximum-scale=1, viewport-fit=cover",
      link: [
        { rel: "manifest", href: `${basePrefix}manifest.webmanifest` },
        { rel: "icon", href: `${basePrefix}favicon.svg`, type: "image/svg+xml" },
        { rel: "apple-touch-icon", href: `${basePrefix}apple-touch-icon.png` },
      ],
      meta: [
        { name: "theme-color", content: "#000000" },
        { name: "format-detection", content: "telephone=no" },
        { name: "apple-mobile-web-app-capable", content: "yes" },
        { name: "apple-mobile-web-app-status-bar-style", content: "black-translucent" },
        { name: "apple-mobile-web-app-title", content: "Nafaq" },
      ],
    },
  },

  css: ["@/assets/css/main.css"],

  // Shared TE-01 primitives (PanelSection, LcdReadout, …) are used unprefixed.
  components: [
    { path: "~/components/ui", pathPrefix: false },
    "~/components",
  ],

  // @nuxt/fonts (installed by Nuxt UI) self-hosts Inter at build time.
  // Nuxt UI's default weights stop at 700; font-black needs 900.
  fonts: {
    families: [
      { name: "Inter", provider: "google", weights: [400, 500, 600, 700, 900] },
      // The mono stack is system fonts only: never fetch or bundle these.
      { name: "SF Mono", provider: "none" },
      { name: "SFMono-Regular", provider: "none" },
      { name: "Menlo", provider: "none" },
      { name: "Consolas", provider: "none" },
      { name: "Liberation Mono", provider: "none" },
    ],
  },

  icon: {
    clientBundle: {
      scan: true,
      // Every icon the app names, bundled explicitly: the static `nuxt
      // generate` build has no icon server, and the scan only runs when the
      // dev server starts. Keep in sync with `grep -rhoE 'i-(lucide|heroicons)-[a-z0-9-]+' app`.
      icons: [
        "heroicons:arrow-right-start-on-rectangle",
        "heroicons:camera",
        "heroicons:exclamation-triangle",
        "heroicons:phone-x-mark",
        "heroicons:star",
        "heroicons:star-solid",
        "lucide:ban",
        "lucide:bluetooth",
        "lucide:camera",
        "lucide:check",
        "lucide:chevron-down",
        "lucide:chevron-left",
        "lucide:chevron-up",
        "lucide:clipboard-paste",
        "lucide:copy",
        "lucide:download",
        "lucide:ellipsis",
        "lucide:house",
        "lucide:lock",
        "lucide:maximize",
        "lucide:message-square",
        "lucide:messages-square",
        "lucide:mic",
        "lucide:mic-off",
        "lucide:minimize",
        "lucide:paperclip",
        "lucide:pause",
        "lucide:pencil",
        "lucide:phone",
        "lucide:phone-off",
        "lucide:play",
        "lucide:plus",
        "lucide:qr-code",
        "lucide:radio-tower",
        "lucide:refresh-cw",
        "lucide:reply",
        "lucide:scan-line",
        "lucide:search",
        "lucide:send",
        "lucide:sliders-horizontal",
        "lucide:smartphone",
        "lucide:switch-camera",
        "lucide:ticket",
        "lucide:trash-2",
        "lucide:triangle-alert",
        "lucide:user-plus",
        "lucide:users",
        "lucide:video",
        "lucide:video-off",
        "lucide:volume-2",
        "lucide:x",
      ],
    },
  },

  devServer: {
    host: process.env.TAURI_DEV_HOST || "localhost",
    port: 3001,
  },

  vite: {
    envPrefix: ["VITE_", "TAURI_"],
    server: {
      strictPort: true,
      // Vite 8 moved the HMR socket options from `server.hmr.*` to `server.ws.*`.
      // Pin the client to the dev host/port so the Android WebView reaches HMR
      // over the LAN (TAURI_DEV_HOST); Nuxt attaches the socket to its listener.
      ws: {
        protocol: "ws",
        host: process.env.TAURI_DEV_HOST || "localhost",
        port: 3001,
      },
      watch: {
        ignored: ["**/src-tauri/**"],
      },
    },
  },
});
