import { mount } from "@vue/test-utils";
import { beforeEach, describe, expect, it, vi } from "vitest";
import AppUpdateModal from "./AppUpdateModal.vue";
import type { UpdateErrorKind, UpdatePlatform, UpdateStatus } from "~/composables/useAppUpdate";

type TestRef<T> = {
  readonly __v_isRef: true;
  value: T;
};

function buttonWithText(wrapper: ReturnType<typeof mount>, text: string) {
  const button = wrapper.findAll("button").find((candidate) => candidate.text() === text);
  if (!button) {
    throw new Error(`Could not find button with text: ${text}`);
  }
  return button;
}

function buttonTexts(wrapper: ReturnType<typeof mount>) {
  return wrapper.findAll("button").map((button) => button.text()).filter(Boolean);
}

function testRef<T>(value: T): TestRef<T> {
  return { __v_isRef: true, value };
}

function computedTestRef<T>(get: () => T) {
  return { __v_isRef: true as const, get value() { return get(); } };
}

const updateState = vi.hoisted(() => ({
  status: testRef("idle" as UpdateStatus),
  latestVersion: testRef<string | null>(null),
  releaseNotes: testRef<string | null>(null),
  downloadedBytes: testRef(0),
  totalBytes: testRef<number | null>(null),
  errorMessage: testRef<string | null>(null),
  errorKind: testRef<UpdateErrorKind | null>(null),
  updatePlatform: testRef<UpdatePlatform>("desktop"),
  downloadAndInstall: vi.fn(),
  checkForUpdate: vi.fn(),
}));

vi.mock("~/composables/useAppUpdate", () => ({
  useAppUpdate: () => ({
    status: updateState.status,
    latestVersion: updateState.latestVersion,
    releaseNotes: updateState.releaseNotes,
    downloadedBytes: updateState.downloadedBytes,
    totalBytes: updateState.totalBytes,
    downloadProgress: computedTestRef(() =>
      updateState.totalBytes.value
        ? Math.round((updateState.downloadedBytes.value / updateState.totalBytes.value) * 100)
        : 0,
    ),
    progressKnown: computedTestRef(() => updateState.totalBytes.value !== null),
    errorMessage: updateState.errorMessage,
    errorKind: updateState.errorKind,
    updatePlatform: updateState.updatePlatform,
    isBusy: computedTestRef(() => ["checking", "downloading", "installing"].includes(updateState.status.value)),
    isUpdateAvailable: computedTestRef(() => updateState.status.value === "available"),
    downloadAndInstall: updateState.downloadAndInstall,
    checkForUpdate: updateState.checkForUpdate,
    checkForUpdateOnce: updateState.checkForUpdate,
  }),
}));

function mountModal() {
  return mount(AppUpdateModal, {
    props: { open: true },
    global: { stubs: updateModalStubs },
  });
}

const MB = 1024 * 1024;

describe("AppUpdateModal", () => {
  beforeEach(() => {
    updateState.status.value = "idle";
    updateState.latestVersion.value = null;
    updateState.releaseNotes.value = null;
    updateState.downloadedBytes.value = 0;
    updateState.totalBytes.value = null;
    updateState.errorMessage.value = null;
    updateState.errorKind.value = null;
    updateState.updatePlatform.value = "desktop";
    vi.clearAllMocks();
  });

  describe("desktop", () => {
    it("renders available update details and starts installation", async () => {
      updateState.status.value = "available";
      updateState.latestVersion.value = "0.9.0";
      updateState.releaseNotes.value = "Signed updater release";

      const wrapper = mountModal();

      expect(wrapper.text()).toContain("UPDATE AVAILABLE");
      expect(wrapper.text()).toContain("Nafaq v0.9.0 is ready to install.");
      expect(wrapper.text()).toContain("Signed updater release");
      expect(wrapper.text()).not.toContain("Android will ask");
      await buttonWithText(wrapper, "Update & restart").trigger("click");
      expect(updateState.downloadAndInstall).toHaveBeenCalledOnce();
    });

    it("renders MB download progress and can be hidden while busy", async () => {
      updateState.status.value = "downloading";
      updateState.latestVersion.value = "0.9.0";
      updateState.downloadedBytes.value = 32 * MB;
      updateState.totalBytes.value = 50 * MB;

      const wrapper = mountModal();

      expect(wrapper.text()).toContain("DOWNLOADING UPDATE");
      expect(wrapper.text()).toContain("32.0 MB of 50.0 MB · 64%");
      await buttonWithText(wrapper, "Hide").trigger("click");
      expect(wrapper.emitted("update:open")).toEqual([[false]]);
    });

    it("drops the action once installing", () => {
      updateState.status.value = "installing";
      updateState.latestVersion.value = "0.9.0";

      const wrapper = mountModal();

      expect(wrapper.text()).toContain("Nafaq will restart shortly");
      expect(buttonTexts(wrapper)).toEqual(["Hide"]);
    });

    it("renders check errors and retries the check", async () => {
      updateState.status.value = "error";
      updateState.errorKind.value = "check";
      updateState.errorMessage.value = "Couldn't reach GitHub to check for updates.";

      const wrapper = mountModal();

      expect(wrapper.text()).toContain("UPDATE CHECK FAILED");
      expect(wrapper.text()).toContain("Couldn't reach GitHub");
      await buttonWithText(wrapper, "Retry").trigger("click");
      expect(updateState.checkForUpdate).toHaveBeenCalledOnce();
      expect(updateState.downloadAndInstall).not.toHaveBeenCalled();
    });

    it("retries the download after a failed install", async () => {
      updateState.status.value = "error";
      updateState.errorKind.value = "download";
      updateState.latestVersion.value = "0.9.0";
      updateState.errorMessage.value = "The download didn't pass its signature check, so it wasn't installed.";

      const wrapper = mountModal();

      expect(wrapper.text()).toContain("UPDATE FAILED");
      expect(wrapper.text()).toContain("signature check");
      await buttonWithText(wrapper, "Try again").trigger("click");
      expect(updateState.downloadAndInstall).toHaveBeenCalledOnce();
      expect(updateState.checkForUpdate).not.toHaveBeenCalled();
    });
  });

  describe("android", () => {
    beforeEach(() => {
      updateState.updatePlatform.value = "android";
      updateState.latestVersion.value = "0.12.1";
    });

    it("offers Download & install with the system-dialog hint", async () => {
      updateState.status.value = "available";

      const wrapper = mountModal();

      expect(wrapper.text()).toContain("Nafaq v0.12.1 is ready to install.");
      expect(wrapper.text()).toContain("Android will ask you to confirm the install.");
      await buttonWithText(wrapper, "Download & install").trigger("click");
      expect(updateState.downloadAndInstall).toHaveBeenCalledOnce();
    });

    it("shows indeterminate progress before the size is known", () => {
      updateState.status.value = "downloading";
      updateState.downloadedBytes.value = 3 * MB;

      const wrapper = mountModal();

      expect(wrapper.text()).toContain("Downloading…");
      expect(wrapper.text()).toContain("3.0 MB");
      expect(wrapper.text()).not.toContain("%");
    });

    it("explains the ready state and reopens the installer", async () => {
      updateState.status.value = "ready";

      const wrapper = mountModal();

      expect(wrapper.text()).toContain("READY TO INSTALL");
      expect(wrapper.text()).toContain(
        "Downloaded. Confirm the install in the system dialog. If you closed it, tap Install to open it again.",
      );
      expect(buttonTexts(wrapper)).toContain("Close");
      await buttonWithText(wrapper, "Install").trigger("click");
      expect(updateState.downloadAndInstall).toHaveBeenCalledOnce();
    });

    it("asks to allow installs on a permission error", async () => {
      updateState.status.value = "error";
      updateState.errorKind.value = "permission";
      updateState.errorMessage.value = "Allow Nafaq to install apps, then tap Install again.";

      const wrapper = mountModal();

      expect(wrapper.text()).toContain("ALLOW INSTALLS");
      expect(wrapper.text()).toContain("Allow Nafaq to install apps, then tap Install again.");
      await buttonWithText(wrapper, "Install").trigger("click");
      expect(updateState.downloadAndInstall).toHaveBeenCalledOnce();
    });

    it("does not call updates desktop-only", () => {
      updateState.latestVersion.value = null;
      updateState.status.value = "uptodate";

      const wrapper = mountModal();

      expect(wrapper.text()).toContain("NAFAQ IS UP TO DATE");
      expect(wrapper.text()).not.toMatch(/desktop app\./i);
    });
  });
});

const updateModalStubs = {
  UModal: {
    props: ["title", "description"],
    template: "<div><h1>{{ title }}</h1><p>{{ description }}</p><slot name=\"close\" /><slot name=\"body\" /><slot name=\"footer\" /></div>",
  },
  UButton: {
    props: ["label", "loading", "disabled", "icon"],
    emits: ["click"],
    template: "<button :disabled=\"disabled\" @click=\"$emit('click', $event)\"><slot>{{ label }}</slot></button>",
  },
  UIcon: {
    template: "<span />",
  },
  UProgress: {
    template: "<div />",
  },
} as const;
