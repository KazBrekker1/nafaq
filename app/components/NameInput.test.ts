import { flushPromises, mount } from "@vue/test-utils";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { defineComponent, h, onUnmounted, onWatcherCleanup, ref, watch } from "vue";

const invokeMock = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

const namePinned = ref(false);
const toastAdd = vi.fn();

// Nuxt auto-imports used by NameInput.vue
Object.assign(globalThis, {
  ref,
  watch,
  onWatcherCleanup,
  onUnmounted,
  useCall: () => ({ namePinned }),
  useToast: () => ({ add: toastAdd }),
});

import NameInput from "./NameInput.vue";

// Native input/blur listeners from NameInput fall through onto the <input>.
const UInputStub = defineComponent({
  props: { modelValue: String },
  emits: ["update:modelValue"],
  setup(props, { emit }) {
    return () => h("input", {
      value: props.modelValue,
      onInput: (e: Event) => emit("update:modelValue", (e.target as HTMLInputElement).value),
    });
  },
});

function mountInput(initial = "") {
  const wrapper = mount(NameInput, {
    props: {
      modelValue: initial,
      "onUpdate:modelValue": (value: string) => wrapper.setProps({ modelValue: value }),
    },
    global: { stubs: { UInput: UInputStub, UIcon: true } },
  });
  return wrapper;
}

describe("NameInput", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    invokeMock.mockClear();
    namePinned.value = false;
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("debounces typing into a single save of the latest name", async () => {
    const wrapper = mountInput();
    const input = wrapper.find("input");

    await input.setValue("Yo");
    vi.advanceTimersByTime(300);
    await input.setValue("Yoss");
    vi.advanceTimersByTime(599);
    expect(invokeMock).not.toHaveBeenCalled();

    vi.advanceTimersByTime(1);
    await flushPromises();
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith("set_pinned_name", { name: "Yoss", pinned: true });
    expect(namePinned.value).toBe(true);
    wrapper.unmount();
  });

  it("flushes a pending edit on unmount instead of dropping it", async () => {
    const wrapper = mountInput();
    await wrapper.find("input").setValue("Amal");
    wrapper.unmount();
    await flushPromises();
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith("set_pinned_name", { name: "Amal", pinned: true });

    // The cancelled debounce timer must not save a second time.
    vi.advanceTimersByTime(1000);
    await flushPromises();
    expect(invokeMock).toHaveBeenCalledTimes(1);
  });

  it("does not write back programmatic updates (startup load)", async () => {
    const wrapper = mountInput();
    await wrapper.setProps({ modelValue: "Loaded" });
    vi.advanceTimersByTime(1000);
    await flushPromises();
    expect(invokeMock).not.toHaveBeenCalled();
    wrapper.unmount();
  });
});
