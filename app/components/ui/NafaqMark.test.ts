import { mount } from "@vue/test-utils";
import { describe, expect, it } from "vitest";
import { nextTick } from "vue";
import NafaqMark from "./NafaqMark.vue";
import {
  MARK_LABELS, MARK_N, MARK_SEGMENTS, UPDATE_STEPS, isClockDriven, markLabel, quantise, relayMarkState, valueFrame,
  type NafaqMarkState,
} from "~/utils/nafaqMark";

const svgOf = (wrapper: ReturnType<typeof mount>) => wrapper.get("svg");
const segOpacities = (wrapper: ReturnType<typeof mount>) =>
  wrapper.findAll(".nm-seg").map(seg => (seg.element as SVGElement).style.opacity);

describe("NafaqMark state → label / attributes", () => {
  it("labels every state, 22 plus idle", () => {
    expect(Object.keys(MARK_LABELS)).toHaveLength(23);
    expect(markLabel("relay-degraded")).toBe("Relay degraded");
    expect(markLabel("call-muted")).toBe("Microphone muted");
    expect(markLabel("call-speaking", 3)).toBe("Speaking");
  });

  it("appends the quantised percentage for progress states", () => {
    expect(markLabel("transfer", 0)).toBe("Transferring, 0%");
    expect(markLabel("transfer", quantise("transfer", 0.5))).toBe("Transferring, 43%");
    expect(markLabel("update", quantise("update", 1))).toBe("Downloading update, 100%");
  });

  it("renders role=img with the state's label and the state hooks for the CSS", () => {
    const wrapper = mount(NafaqMark, { props: { state: "relay-connecting", size: 28 } });
    const svg = svgOf(wrapper);
    expect(svg.attributes("role")).toBe("img");
    expect(svg.attributes("aria-label")).toBe("Relay connecting");
    expect(svg.attributes("data-state")).toBe("relay-connecting");
    expect(svg.attributes("data-detail")).toBe("compact");
    expect(svg.classes()).toContain("nm");
    expect(wrapper.findAll(".nm-seg")).toHaveLength(MARK_N);
    expect(wrapper.find(".nm-s4").attributes("d")).toBe(MARK_SEGMENTS[3]);
  });

  it("is aria-hidden with no role when decorative; label overrides the state name", async () => {
    const wrapper = mount(NafaqMark, { props: { state: "call-incoming", decorative: true } });
    expect(svgOf(wrapper).attributes("aria-hidden")).toBe("true");
    expect(svgOf(wrapper).attributes("role")).toBeUndefined();
    expect(svgOf(wrapper).attributes("aria-label")).toBeUndefined();
    await wrapper.setProps({ decorative: false, label: "Omar is calling" });
    expect(svgOf(wrapper).attributes("aria-label")).toBe("Omar is calling");
  });

  it("uses full detail from 40px, and draws ribs / packet only where a state uses them", async () => {
    const wrapper = mount(NafaqMark, { props: { state: "call-incoming", size: 40 } });
    expect(svgOf(wrapper).attributes("data-detail")).toBe("full");
    expect(wrapper.findAll(".nm-rib")).toHaveLength(2);
    expect(wrapper.find(".nm-packet").exists()).toBe(false);
    await wrapper.setProps({ size: 39 });
    expect(wrapper.findAll(".nm-rib")).toHaveLength(0);
    await wrapper.setProps({ size: 20, detail: "full" });
    expect(svgOf(wrapper).attributes("data-detail")).toBe("full");
    await wrapper.setProps({ state: "path-direct" });
    expect(wrapper.find(".nm-packet").exists()).toBe(true);
  });

  it("marks a one-shot as settled when mounted with instantOnMount, but never boot", async () => {
    const online = mount(NafaqMark, { props: { state: "relay-online", instantOnMount: true } });
    expect(svgOf(online).attributes("data-settled")).toBe("");
    await online.setProps({ state: "relay-degraded" });
    await online.setProps({ state: "relay-online" });
    expect(svgOf(online).attributes("data-settled")).toBeUndefined();

    const boot = mount(NafaqMark, { props: { state: "boot", instantOnMount: true } });
    expect(svgOf(boot).attributes("data-settled")).toBeUndefined();
  });

  it("emits settled once when a one-shot's animation ends", async () => {
    const wrapper = mount(NafaqMark, { props: { state: "success" } });
    const end = new Event("animationend") as AnimationEvent;
    Object.defineProperty(end, "animationName", { value: "nm-success-dot" });
    svgOf(wrapper).element.dispatchEvent(end);
    svgOf(wrapper).element.dispatchEvent(end);
    await nextTick();
    expect(wrapper.emitted("settled")).toEqual([["success"]]);
  });
});

describe("NafaqMark value quantisation", () => {
  it("transfer: N cells, complete only at 1", () => {
    expect(quantise("transfer", 0)).toBe(0);
    expect(quantise("transfer", 0.14)).toBe(0);
    expect(quantise("transfer", 1 / 7)).toBe(1);
    expect(quantise("transfer", 0.999)).toBe(6);
    expect(quantise("transfer", 1)).toBe(MARK_N);
    expect(quantise("transfer", 7)).toBe(MARK_N);
    expect(quantise("transfer", -1)).toBe(0);
    expect(quantise("transfer", Number.NaN)).toBe(0);
    expect(quantise("transfer", null)).toBe(0);
  });

  it("update: 24 bowl steps; call-speaking: crown + 1 levels; others ignore value", () => {
    expect(quantise("update", 0.5)).toBe(12);
    expect(quantise("update", 0.999)).toBe(23);
    expect(quantise("update", 1)).toBe(UPDATE_STEPS);
    expect(quantise("call-speaking", 0.1)).toBe(0);
    expect(quantise("call-speaking", 0.5)).toBe(2);
    expect(quantise("call-speaking", 1)).toBe(4);
    expect(quantise("relay-online", 0.7)).toBe(0);
  });

  it("frames: lit done cells, a half-lit cursor, the bowl filled by dashoffset", () => {
    const xfer = valueFrame("transfer", 3, false)!;
    expect(xfer.segs).toEqual([1, 1, 1, 0.45, 0.16, 0.16, 0.16]);
    expect(xfer.active).toBe(3);
    expect(xfer.dot).toBe(0.16);
    expect(valueFrame("transfer", MARK_N, false)!.segs.every(o => o === 1)).toBe(true);

    expect(valueFrame("update", 6, false)!.fill).toEqual({ dasharray: "100 100", offset: 75 });
    expect(valueFrame("update", UPDATE_STEPS, false)!.fill).toBeNull();

    const speak = valueFrame("call-speaking", 2, false)!;
    expect(speak.segs).toEqual([1, 1, 0.4, 0.4, 0.4, 1, 1]);
    expect(speak.dotScale).toBeCloseTo(1.24);
    expect(valueFrame("call-speaking", 2, true)!.dotScale).toBe(1);
    expect(valueFrame("relay-online", 0, false)).toBeNull();
  });

  it("only patches the DOM when the step changes", async () => {
    const wrapper = mount(NafaqMark, { props: { state: "transfer", value: 0.3, size: 20 } });
    expect(segOpacities(wrapper)).toEqual(["1", "1", "0.45", "0.16", "0.16", "0.16", "0.16"]);
    expect(wrapper.find(".nm-s3").classes()).toContain("nm-active");
    const before = wrapper.html();
    await wrapper.setProps({ value: 0.4 });
    expect(wrapper.html()).toBe(before);
    await wrapper.setProps({ value: 0.45 });
    expect(segOpacities(wrapper)).toEqual(["1", "1", "1", "0.45", "0.16", "0.16", "0.16"]);
  });

  it("drops the inline frame when leaving a value state, so the keyframes take over", async () => {
    const wrapper = mount(NafaqMark, { props: { state: "transfer", value: 0.5 } });
    await wrapper.setProps({ state: "success" });
    expect(segOpacities(wrapper).every(o => o === "")).toBe(true);
    expect(wrapper.find(".nm-active").exists()).toBe(false);
  });
});

describe("NafaqMark helpers", () => {
  it("maps relay status to the relay states, boot until the node exists", () => {
    const cases: Array<[Parameters<typeof relayMarkState>, NafaqMarkState]> = [
      [["starting", false], "boot"],
      [["starting", true], "relay-connecting"],
      [["connecting", true], "relay-connecting"],
      [["online", true], "relay-online"],
      [["degraded", true], "relay-degraded"],
      [["offline", false], "relay-offline"],
    ];
    for (const [args, expected] of cases) expect(relayMarkState(...args)).toBe(expected);
  });

  it("runs nothing on a clock at rest", () => {
    expect(isClockDriven("idle", 0)).toBe(false);
    expect(isClockDriven("call-muted", 0)).toBe(false);
    expect(isClockDriven("update", 5)).toBe(false);
    expect(isClockDriven("call-speaking", 2)).toBe(false);
    expect(isClockDriven("transfer", 3)).toBe(true);
    expect(isClockDriven("transfer", MARK_N)).toBe(false);
    expect(isClockDriven("relay-connecting", 0)).toBe(true);
  });
});
