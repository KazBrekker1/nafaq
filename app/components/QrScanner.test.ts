import { flushPromises, mount } from "@vue/test-utils";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { defineComponent, h, nextTick, onBeforeUnmount, ref, useTemplateRef, watch } from "vue";

// Nuxt auto-imports used by QrScanner.vue
Object.assign(globalThis, { nextTick, onBeforeUnmount, ref, useTemplateRef, watch });

const scannerMocks = vi.hoisted(() => {
  const instances: Array<{
    start: ReturnType<typeof vi.fn>;
    stop: ReturnType<typeof vi.fn>;
    destroy: ReturnType<typeof vi.fn>;
    onDecode: (result: { data: string }) => void;
  }> = [];

  let nextStartError: Error | null = null;

  class MockQrScanner {
    start = vi.fn(() => {
      if (nextStartError) {
        const err = nextStartError;
        nextStartError = null;
        return Promise.reject(err);
      }
      return Promise.resolve(undefined);
    });
    stop = vi.fn();
    destroy = vi.fn();
    onDecode: (result: { data: string }) => void;

    constructor(_el: HTMLVideoElement, onDecode: (result: { data: string }) => void) {
      this.onDecode = onDecode;
      instances.push(this);
    }
  }

  return {
    MockQrScanner,
    instances,
    failNextStart(err: Error) {
      nextStartError = err;
    },
  };
});

vi.mock("qr-scanner", () => ({
  default: scannerMocks.MockQrScanner,
}));

import QrScannerModal from "./QrScanner.vue";

const UModalStub = defineComponent({
  props: { open: Boolean, title: String },
  emits: ["update:open"],
  setup(props, { slots }) {
    return () => (props.open ? h("div", { class: "modal" }, [slots.body?.(), slots.footer?.()]) : null);
  },
});

const UAlertStub = defineComponent({
  props: { description: String },
  setup(props) {
    return () => h("div", { class: "alert" }, props.description);
  },
});

const UButtonStub = defineComponent({
  props: { label: String },
  emits: ["click"],
  setup(props, { emit }) {
    return () => h("button", { onClick: () => emit("click") }, props.label);
  },
});

const UIconStub = defineComponent({ setup: () => () => h("span") });

describe("QrScanner", () => {
  beforeEach(() => {
    scannerMocks.instances.length = 0;
  });

  it("clears 'Opening camera...' once start() resolves without destroying the live instance", async () => {
    const wrapper = mount(QrScannerModal, {
      props: { open: false },
      global: {
        stubs: { UModal: UModalStub, UAlert: UAlertStub, UButton: UButtonStub, UIcon: UIconStub },
      },
    });

    await wrapper.setProps({ open: true });
    await flushPromises();

    expect(scannerMocks.instances).toHaveLength(1);
    const inst = scannerMocks.instances[0]!;
    expect(inst.start).toHaveBeenCalledTimes(1);
    expect(inst.destroy).not.toHaveBeenCalled();
    expect(wrapper.text()).not.toContain("Opening camera...");

    // Scanning emits the ticket and closes the modal.
    inst.onDecode({ data: "nafaq-call-v1:abc123" });
    await flushPromises();
    expect(wrapper.emitted("scan")).toEqual([["nafaq-call-v1:abc123"]]);
    expect(wrapper.emitted("update:open")).toEqual([[false]]);

    wrapper.unmount();
  });

  it("surfaces camera errors instead of staying stuck on loading", async () => {
    const wrapper = mount(QrScannerModal, {
      props: { open: false },
      global: {
        stubs: { UModal: UModalStub, UAlert: UAlertStub, UButton: UButtonStub, UIcon: UIconStub },
      },
    });

    scannerMocks.failNextStart(new Error("Camera not found."));

    await wrapper.setProps({ open: true });
    await flushPromises();

    expect(wrapper.find(".alert").text()).toContain("No camera found");
    wrapper.unmount();
  });
});
