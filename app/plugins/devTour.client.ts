import { invoke } from "@tauri-apps/api/core";

// Layout tour for visual checks, only when the app was launched with
// NAFAQ_DEV_TOUR=<file>: visits every screen at several window sizes and
// reports each step (a watcher script captures the window).

const SIZES = [
  { name: "full", width: 1720, height: 1000 },
  { name: "wide", width: 1440, height: 900 },
  { name: "mid", width: 1100, height: 750 },
  { name: "narrow", width: 820, height: 700 },
] as const;
const SETTLE_MS = 1500;
const HOLD_MS = 2000;

const sleep = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

async function step(name: string) {
  await sleep(SETTLE_MS);
  await invoke("dev_tour_ready", { step: name });
  await sleep(HOLD_MS);
}

function clickFirstContact() {
  const row = document.querySelector<HTMLButtonElement>("button[class*='lg:after:absolute']");
  row?.click();
}

export default defineNuxtPlugin(() => {
  if (!("__TAURI_INTERNALS__" in window)) return;
  invoke<boolean>("dev_tour_enabled").then(async (enabled) => {
    if (!enabled) return;
    const { nodeReady, createCall, endCall } = useCall();
    while (!nodeReady.value) await sleep(500);
    await sleep(2000);
    const { conversationList } = useDM();
    const peer = conversationList.value[0]?.peerId;

    for (const size of SIZES) {
      await invoke("dev_tour_resize", { width: size.width, height: size.height });
      const routes: [string, string][] = [["home", "/"], ["messages", "/messages"], ["contacts", "/contacts"], ["settings", "/settings"]];
      if (peer) routes.splice(2, 0, ["dm", `/dm/${peer}`]);
      for (const [name, path] of routes) {
        await navigateTo(path);
        if (name === "contacts") { await sleep(500); clickFirstContact(); }
        await step(`${size.name}-${name}`);
      }
    }

    if (await createCall()) {
      await navigateTo("/call");
      for (const size of SIZES) {
        await invoke("dev_tour_resize", { width: size.width, height: size.height });
        await step(`${size.name}-call-lobby`);
      }
      await endCall();
    }
    await invoke("dev_tour_ready", { step: "done" });
  }).catch(() => {});
});
