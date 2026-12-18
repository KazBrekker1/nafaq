import { createPwaBackend } from "~/utils/pwaBackend";

/**
 * Browser / iOS Safari PWA bootstrap plugin.
 *
 * - Inside native Tauri (macOS, Windows, Linux, Android), `window.__TAURI_INTERNALS__`
 *   already exists and this plugin does nothing.
 * - Inside a regular browser or installed iOS/Android PWA, this plugin installs
 *   the Iroh-Wasm + IndexedDB shim on `window.__TAURI_INTERNALS__` so all
 *   existing Nafaq composables (`useDM`, `useContacts`, `useGroupDM`,
 *   `useNodeRuntime`, `useRelayConfig`, etc.) work out of the box, and
 *   registers the offline Service Worker (`./sw.js`).
 */
export default defineNuxtPlugin({
  name: "pwa-bridge",
  enforce: "pre",
  setup() {
    if (typeof window === "undefined") return;

    const win = window as unknown as Record<string, unknown>;
    if (win.__TAURI_INTERNALS__) {
      // Native Tauri environment — never interfere.
      return;
    }

    const runtimeConfig = useRuntimeConfig();
    const baseURL = runtimeConfig.app?.baseURL || "/";
    const backend = createPwaBackend({ baseURL });

    win.__TAURI_INTERNALS__ = {
      invoke: (cmd: string, args?: Record<string, unknown>) => backend.invoke(cmd, args),
      transformCallback: (cb?: (payload: unknown) => void, once?: boolean) =>
        backend.transformCallback(cb, once),
      convertFileSrc: (filePath: string) => backend.convertFileSrc(filePath),
      metadata: {
        currentWindow: { label: "main" },
        currentWebview: { label: "main" },
      },
    };

    win.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
      unregisterListener: (event: string, eventId: number) =>
        backend.unregisterListener(event, eventId),
    };

    win.__TAURI_OS_PLUGIN_INTERNALS__ = {
      platform: "web",
      eol: "\n",
      version: "",
      family: "unix",
      os_type: "web",
      arch: "wasm",
    };

    win.__NAFAQ_PWA__ = true;

    // Register Service Worker for offline shell caching & iOS/Android PWA installability
    if ("serviceWorker" in navigator && window.location.protocol === "https:") {
      const swUrl = `${baseURL.endsWith("/") ? baseURL : `${baseURL}/`}sw.js`;
      navigator.serviceWorker.register(swUrl).catch((err) => {
        console.warn("[pwa] Service worker registration failed:", err);
      });
    }
  },
});
