import { invoke } from "@tauri-apps/api/core";

// Mirrors WebView warnings/errors (and `[stats]` info lines) into the Rust
// log (stdout + nafaq.log), so one log carries both halves of a call issue.
// Test hooks (env vars set by whoever launches the app): NAFAQ_DEV_AUTOJOIN
// joins a call ticket on startup; NAFAQ_DEV_AUTOHOST=<file> hosts a call and
// writes its ticket there. See src-tauri/src/media_bot.rs.

function format(args: unknown[]): string {
  return args
    .map((a) => {
      if (a instanceof Error) return `${a.name}: ${a.message}`;
      if (typeof a === "string") return a;
      try { return JSON.stringify(a); } catch { return String(a); }
    })
    .join(" ");
}

function forward(level: "info" | "warn" | "error", args: unknown[]) {
  invoke("frontend_log", { level, message: format(args) }).catch(() => {});
}

export default defineNuxtPlugin(() => {
  if (!("__TAURI_INTERNALS__" in window)) return;

  const original = { info: console.info, warn: console.warn, error: console.error };
  console.warn = (...args: unknown[]) => { original.warn(...args); forward("warn", args); };
  console.error = (...args: unknown[]) => { original.error(...args); forward("error", args); };
  console.info = (...args: unknown[]) => {
    original.info(...args);
    if (typeof args[0] === "string" && args[0].startsWith("[stats]")) forward("info", args);
  };
  window.addEventListener("error", (e) => forward("error", [`uncaught: ${e.message} @ ${e.filename}:${e.lineno}`]));
  window.addEventListener("unhandledrejection", (e) => forward("error", ["unhandled rejection:", e.reason]));

  invoke<string | null>("dev_autojoin_ticket")
    .then((ticket) => {
      if (!ticket) return;
      const { joinCall, nodeReady } = useCall();
      const stop = watch(nodeReady, (ready) => {
        if (!ready) return;
        queueMicrotask(() => stop());
        void joinCall(ticket);
        void navigateTo("/call");
      }, { immediate: true });
    })
    .catch(() => {});

  invoke<boolean>("dev_autohost_publish", { ticket: null })
    .then((enabled) => {
      if (!enabled) return;
      const { createCall, nodeReady } = useCall();
      const stop = watch(nodeReady, async (ready) => {
        if (!ready) return;
        queueMicrotask(() => stop());
        const ticket = await createCall();
        if (!ticket) return;
        void navigateTo("/call");
        await invoke("dev_autohost_publish", { ticket });
      }, { immediate: true });
    })
    .catch(() => {});
});
