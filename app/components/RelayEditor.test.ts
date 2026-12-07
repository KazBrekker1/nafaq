import { flushPromises, mount } from "@vue/test-utils";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ref } from "vue";
import RelayEditor from "./RelayEditor.vue";
import type { RelayProbeErrorKind, RelayProbeResult } from "~/composables/useRelayConfig";

const relay = vi.hoisted(() => ({ probe: vi.fn(), savePreset: vi.fn() }));
vi.mock("~/composables/useRelayConfig", () => ({
  useRelayConfig: () => ({ ...relay, config: ref({ presets: [] }) }),
}));

const stubs = {
  UFormField: { props: ["label"], template: "<div><slot name=\"label\">{{ label }}</slot><slot /></div>" },
  UInput: {
    props: ["modelValue"],
    emits: ["update:modelValue"],
    template: "<span><input :value=\"modelValue\" @input=\"$emit('update:modelValue', $event.target.value)\" /><slot name=\"trailing\" /></span>",
  },
  UButton: {
    props: ["label", "disabled", "loading"],
    emits: ["click"],
    template: "<button :disabled=\"disabled\" @click=\"$emit('click', $event)\">{{ label }}</button>",
  },
  UAlert: { props: ["description"], template: "<div class=\"alert\">{{ description }}</div>" },
  LcdReadout: { template: "<div><slot /></div>" },
  StatusLed: { template: "<i />" },
};

function probeResult(overrides: Partial<RelayProbeResult> = {}): RelayProbeResult {
  return {
    ok: true, normalizedUrl: "https://relay.example.com", tlsOk: true, publicHostOk: true,
    protocolVersion: "iroh-relay-v3", accessOk: true, rttMs: 24, errorKind: null, errorMessage: null,
    ...overrides,
  };
}

function failed(errorKind: RelayProbeErrorKind) {
  return probeResult({ ok: false, accessOk: false, rttMs: null, errorKind, errorMessage: "detail" });
}

async function mountAndTest(result: RelayProbeResult) {
  relay.probe.mockResolvedValue(result);
  const wrapper = mount(RelayEditor, { props: { nodeId: "4ee1abcd" }, global: { stubs } });
  await wrapper.find("input").setValue("https://relay.example.com");
  await wrapper.find("form").trigger("submit");
  await flushPromises();
  return wrapper;
}

const button = (wrapper: ReturnType<typeof mount>, label: string) =>
  wrapper.findAll("button").find(b => b.text() === label);

describe("RelayEditor", () => {
  beforeEach(() => vi.clearAllMocks());

  it("shows the three handshake rows and enables save after a passing probe", async () => {
    const wrapper = await mountAndTest(probeResult());
    const text = wrapper.text();

    expect(relay.probe).toHaveBeenCalledWith("https://relay.example.com", "");
    expect(text).toContain("TLS & host");
    expect(text).toContain("iroh-relay-v3");
    expect(text).toContain("handshake accepted · 24 ms");
    expect(button(wrapper, "Save & use relay")!.attributes("disabled")).toBeUndefined();
  });

  it.each([
    ["no_answer", "No answer"],
    ["not_a_relay", "Not a relay"],
    ["old_protocol", "Old protocol"],
    ["blocked_host", "Blocked host"],
    ["invalid_url", "Invalid address"],
  ] as const)("maps %s to its failure card and keeps save disabled", async (kind, title) => {
    const wrapper = await mountAndTest(failed(kind));

    expect(wrapper.text()).toContain(title);
    expect(wrapper.text()).not.toContain("TLS & host");
    expect(button(wrapper, "Copy Node ID")).toBeUndefined();
    expect(button(wrapper, "Save & use relay")!.attributes("disabled")).toBeDefined();
  });

  it("offers Copy Node ID and the private-relay note on access denied", async () => {
    const wrapper = await mountAndTest(failed("access_denied"));

    expect(wrapper.text()).toContain("Access denied");
    expect(button(wrapper, "Copy Node ID")).toBeDefined();
    expect(wrapper.text()).toContain("Private relay");
  });

  it("drops a probe result once the URL changes", async () => {
    const wrapper = await mountAndTest(probeResult());
    await wrapper.find("input").setValue("https://other.example.com");

    expect(wrapper.text()).not.toContain("TLS & host");
    expect(button(wrapper, "Save & use relay")!.attributes("disabled")).toBeDefined();
  });

  it("saves the normalized URL and emits the new preset", async () => {
    const preset = { id: "new", name: "relay.example.com", url: "https://relay.example.com", hasToken: false, isDefault: false };
    relay.savePreset.mockResolvedValue({ presets: [preset] });
    const wrapper = await mountAndTest(probeResult());

    await button(wrapper, "Save & use relay")!.trigger("click");
    await flushPromises();

    expect(relay.savePreset).toHaveBeenCalledWith("", "https://relay.example.com", "", undefined);
    expect(wrapper.emitted("saved")).toEqual([[preset]]);
  });
});
