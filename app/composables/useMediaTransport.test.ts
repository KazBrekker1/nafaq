import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn(async (..._args: unknown[]) => undefined));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("./useSettings", () => ({ useSettings: () => ({ settings: { value: {} } }) }));

const { useMediaTransport } = await import("./useMediaTransport");
const { peerMediaStates } = await import("./media/shared");

function controls() {
  return invoke.mock.calls
    .filter(([cmd]) => cmd === "send_control")
    .map(([, args]) => (args as { action: { action: string; layer: string } }).action)
    .map(({ action, layer }) => `${action}:${layer}`);
}

describe("setPeerVideoLayer", () => {
  beforeEach(() => {
    invoke.mockClear();
    peerMediaStates.clear();
  });

  it("requests each layer change once and resyncs only when video resumes", async () => {
    const transport = useMediaTransport();
    // Peers start on High (the sender's default): nothing to send.
    await transport.setPeerVideoLayer("p", "high");
    expect(controls()).toEqual([]);

    await transport.setPeerVideoLayer("p", "low");
    await transport.setPeerVideoLayer("p", "low");
    expect(controls()).toEqual(["video_quality_request:low"]);

    await transport.setPeerVideoLayer("p", "none");
    await transport.setPeerVideoLayer("p", "none");
    // Back from paused: a keyframe of the layer we now receive comes first.
    await transport.setPeerVideoLayer("p", "low");
    await transport.setPeerVideoLayer("p", "high");
    expect(controls()).toEqual([
      "video_quality_request:low",
      "video_quality_request:none",
      "keyframe_request:low",
      "video_quality_request:low",
      "video_quality_request:high",
    ]);
    expect(peerMediaStates.get("p")?.videoLayer).toBe("high");
  });

  it("setPeerVideoPaused maps to none / high", async () => {
    const transport = useMediaTransport();
    await transport.setPeerVideoPaused("q", true);
    await transport.setPeerVideoPaused("q", false);
    expect(controls()).toEqual(["video_quality_request:none", "keyframe_request:high", "video_quality_request:high"]);
  });
});
