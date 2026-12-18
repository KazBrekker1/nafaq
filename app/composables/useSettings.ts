import { invoke } from "@tauri-apps/api/core";
import { ref } from "vue";

// The display name is not here: it lives in the pinned-name store
// (get_pinned_name / set_pinned_name, loaded by useCall).
export type ThemePreference = "system" | "light" | "dark";

export interface AppSettings {
  preferredMic: string | null;
  preferredCamera: string | null;
  preferredSpeaker: string | null;
  videoQuality: "auto" | "low" | "medium" | "high";
  dataSaver: boolean;
  /** Desktop: close to the tray. Android: keep the foreground service running. */
  runInBackground: boolean;
  launchAtLogin: boolean;
  notificationsEnabled: boolean;
  theme: ThemePreference;
  soundEffectsEnabled: boolean;
}

const settings = ref<AppSettings>({
  preferredMic: null,
  preferredCamera: null,
  preferredSpeaker: null,
  videoQuality: "auto",
  dataSaver: false,
  // Until get_settings answers with the platform's real defaults.
  runInBackground: false,
  launchAtLogin: false,
  notificationsEnabled: true,
  theme: "system",
  soundEffectsEnabled: true,
});

let loadPromise: Promise<void> | null = null;
// Keys saved locally before the initial load resolved; the (older) stored
// values must not overwrite them.
const savedBeforeLoad = new Set<keyof AppSettings>();
let loadDone = false;

function load(): Promise<void> {
  // Shared by every useSettings() caller at startup. A failed load is not
  // cached: the next caller (or ensureLoaded) retries instead of the app
  // running on defaults for the rest of the session.
  loadPromise ??= (async () => {
    try {
      const stored = await invoke<Partial<AppSettings>>("get_settings");
      for (const key of Object.keys(stored ?? {}) as Array<keyof AppSettings>) {
        if (key in settings.value && !savedBeforeLoad.has(key)) {
          (settings.value as Record<string, unknown>)[key] = stored[key];
        }
      }
      loadDone = true;
      savedBeforeLoad.clear();
    } catch (e) {
      console.warn("[settings] get_settings failed:", e);
      loadPromise = null;
    }
  })();
  return loadPromise;
}

/** Resolves once stored settings are applied (or the attempt failed). */
export function ensureLoaded(): Promise<void> {
  return load();
}

export function useSettings() {
  // Optimistic: applied immediately, reverted if the backend rejects it.
  // Resolves false (and logs) on failure so callers can surface it.
  async function save(patch: Partial<AppSettings>): Promise<boolean> {
    const keys = Object.keys(patch) as Array<keyof AppSettings>;
    const previous = Object.fromEntries(keys.map(k => [k, settings.value[k]]));
    const wasLoaded = loadDone;
    Object.assign(settings.value, patch);
    if (!wasLoaded) keys.forEach(k => savedBeforeLoad.add(k));
    try {
      await invoke("update_settings", { settings: patch });
      return true;
    } catch (e) {
      console.warn("[settings] update_settings failed:", e);
      let needsReload = false;
      for (const key of keys) {
        // Only undo our own write, not a newer save of the same key.
        if (settings.value[key] === patch[key]) {
          (settings.value as Record<string, unknown>)[key] = previous[key];
          savedBeforeLoad.delete(key);
          if (!wasLoaded) needsReload = true;
        }
      }
      if (needsReload) {
        loadDone = false;
        loadPromise = null;
        void load();
      }
      return false;
    }
  }

  void load();

  return { settings, save, ensureLoaded };
}
