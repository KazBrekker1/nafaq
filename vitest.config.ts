import vue from "@vitejs/plugin-vue";
import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [vue()],
  // Nuxt's client flag; the app is client-only (ssr: false).
  define: { "import.meta.client": "true" },
  resolve: {
    alias: {
      "~": fileURLToPath(new URL("./app", import.meta.url)),
    },
  },
  test: {
    environment: "happy-dom",
    include: ["app/**/*.test.ts", "tests/**/*.test.ts"],
  },
});
