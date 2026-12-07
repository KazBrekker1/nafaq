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
      viewport: "width=device-width, initial-scale=1, viewport-fit=cover",
      meta: [
        { name: "theme-color", content: "#000000" },
        { name: "format-detection", content: "telephone=no" },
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
      // Call dock / lobby icons: always bundled (static `nuxt generate` has no
      // icon server, and the scan only runs when the dev server starts).
      icons: [
        "lucide:mic",
        "lucide:mic-off",
        "lucide:video",
        "lucide:video-off",
        "lucide:switch-camera",
        "lucide:message-square",
        "lucide:qr-code",
        "lucide:user-plus",
        "lucide:phone-off",
        "lucide:ellipsis",
        "lucide:chevron-up",
        "lucide:check",
        "lucide:volume-2",
        "lucide:smartphone",
        "lucide:bluetooth",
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
