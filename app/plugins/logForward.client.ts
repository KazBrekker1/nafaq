import { invoke } from "@tauri-apps/api/core";

// Mirrors WebView warnings/errors (and `[stats]` info lines) into the Rust
// log, so desktop stdout / Android logcat carry both halves of a call issue.
// Also, in debug builds, joins the call ticket given in NAFAQ_DEV_AUTOJOIN.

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
});
