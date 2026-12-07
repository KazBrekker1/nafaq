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

  // @nuxt/fonts (installed by Nuxt UI) self-hosts Inter at build time.
  // Nuxt UI's default weights stop at 700; font-black needs 900.
  fonts: {
    families: [
      { name: "Inter", provider: "google", weights: [400, 500, 600, 700, 900] },
    ],
  },

  icon: {
    clientBundle: {
      scan: true,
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
