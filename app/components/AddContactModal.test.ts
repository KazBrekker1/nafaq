import { flushPromises, mount } from "@vue/test-utils";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { computed, ref, watch } from "vue";

const mocks = vi.hoisted(() => ({
  add: vi.fn(),
  parseContactAddress: vi.fn(),
  parseSetupUri: vi.fn(),
  navigateTo: vi.fn(),
}));

vi.mock("~/composables/useRelayConfig", () => ({ RELAY_SETUP_PREFIX: "nafaq-relay-v1:" }));

// Nuxt auto-imports used by AddContactModal.vue
Object.assign(globalThis, {
  computed, ref, watch,
  navigateTo: mocks.navigateTo,
  useContacts: () => ({ add: mocks.add }),
  useCall: () => ({ joinCall: vi.fn(), state: ref("idle") }),
  useRelayConfig: () => ({ parseContactAddress: mocks.parseContactAddress, parseSetupUri: mocks.parseSetupUri }),
});

const { default: AddContactModal } = await import("./AddContactModal.vue");

const stubs = {
  UModal: { template: "<div><slot name=\"body\" /><slot name=\"footer\" /></div>" },
  UFormField: { props: ["label"], template: "<div>{{ label }}<slot /></div>" },
  UInput: {
    props: ["modelValue", "placeholder"],
    emits: ["update:modelValue"],
    template: "<input :value=\"modelValue\" :placeholder=\"placeholder\" @input=\"$emit('update:modelValue', $event.target.value)\" />",
  },
  UButton: {
    props: ["label", "disabled"],
    emits: ["click"],
    template: "<button :disabled=\"disabled\" @click=\"$emit('click', $event)\">{{ label }}</button>",
  },
  UAlert: {
    props: ["title", "description", "actions"],
    template: "<div class=\"alert\">{{ title }} {{ description }}<button v-for=\"a in actions ?? []\" :key=\"a.label\" @click=\"a.onClick\">{{ a.label }}</button></div>",
  },
  QrScanner: { template: "<div />" },
};

const ID = "c4941f0a77be02c4e91d5a3f0b62d7c813e59fa04c2186bd70e92f14a3c66732";

function mountModal() {
  return mount(AddContactModal, { props: { open: true }, global: { stubs } });
}
const button = (wrapper: ReturnType<typeof mount>, label: string) =>
  wrapper.findAll("button").find(b => b.text() === label)!;

describe("AddContactModal", () => {
  beforeEach(() => vi.clearAllMocks());

  it("parses a nafaq: address and saves the contact with its relay", async () => {
    mocks.parseContactAddress.mockResolvedValue({ nodeId: ID, relayUrl: "https://relay.layla.net" });
    const wrapper = mountModal();
    const [address, name] = wrapper.findAll("input");

    expect(address!.attributes("placeholder")).toContain("nafaq: address");
    await address!.setValue(`nafaq:${ID}@relay.layla.net`);
    await name!.setValue("Layla");
    await button(wrapper, "Save").trigger("click");
    await flushPromises();

    expect(mocks.parseContactAddress).toHaveBeenCalledWith(`nafaq:${ID}@relay.layla.net`);
    expect(mocks.add).toHaveBeenCalledWith(expect.objectContaining({
      node_id: ID, display_name: "Layla", relay_url: "https://relay.layla.net",
    }));
    expect(wrapper.emitted("update:open")).toEqual([[false]]);
  });

  it("saves a bare node ID on the default relay", async () => {
    mocks.parseContactAddress.mockResolvedValue({ nodeId: ID, relayUrl: null });
    const wrapper = mountModal();

    await wrapper.find("input").setValue(ID);
    await button(wrapper, "Save").trigger("click");
    await flushPromises();

    expect(mocks.add).toHaveBeenCalledWith(expect.objectContaining({ node_id: ID, relay_url: null }));
  });

  it("shows the parse error instead of saving", async () => {
    mocks.parseContactAddress.mockRejectedValue("Invalid contact address");
    const wrapper = mountModal();

    await wrapper.find("input").setValue("nafaq:nope");
    await button(wrapper, "Save").trigger("click");
    await flushPromises();

    expect(mocks.add).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain("Invalid contact address");
  });

  it("offers relay setup and the bundled contact for a nafaq-relay-v1: link", async () => {
    mocks.parseSetupUri.mockResolvedValue({
      url: "https://relay.example.com", name: "Family", authToken: "t", contactNodeId: ID, contactName: "Hamza",
    });
    const wrapper = mountModal();

    await wrapper.find("input").setValue("nafaq-relay-v1:abc");
    await flushPromises();

    expect(wrapper.text()).toContain("This is a relay setup link");
    expect(button(wrapper, "Save").attributes("disabled")).toBeDefined();

    await button(wrapper, "Add Hamza").trigger("click");
    await flushPromises();
    expect(mocks.add).toHaveBeenCalledWith(expect.objectContaining({
      node_id: ID, display_name: "Hamza", relay_url: "https://relay.example.com",
    }));

    await button(wrapper, "Set up relay").trigger("click");
    expect(mocks.navigateTo).toHaveBeenCalledWith({ path: "/settings", query: { relaySetup: "nafaq-relay-v1:abc" } });
  });
});
