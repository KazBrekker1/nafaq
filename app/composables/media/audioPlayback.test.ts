import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => undefined) }));
vi.mock("~/composables/useSettings", () => ({ useSettings: () => ({ settings: { value: {} } }) }));

const { activeSpeaker, closePlayback, getPeerAudioPlayoutUs, handleMixedAudio, peerSpeakingMap, resetSpeakers, startActiveSpeakerDetection } =
  await import("./audioPlayback");
const { peerMediaStates, setPeerIdsProvider } = await import("./shared");

const pcm = new Int16Array(960);
const frame = (levels: Record<string, number>, mixTsUs = 1_000_000) =>
  handleMixedAudio(mixTsUs, Object.entries(levels).map(([peerId, rms]) => ({ peerId, rms, tsUs: mixTsUs + 5_000 })), pcm);

// 20 ms of mixed frames with these levels.
async function talk(ms: number, levels: Record<string, number>) {
  for (let t = 0; t < ms; t += 20) {
    frame(levels);
    await vi.advanceTimersByTimeAsync(20);
  }
}

describe("mixed audio speaking detection", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    setPeerIdsProvider(() => ["alice", "bob"]);
  });

  afterEach(async () => {
    await closePlayback();
    peerMediaStates.clear();
    resetSpeakers();
    setPeerIdsProvider(null);
    vi.useRealTimers();
  });

  it("marks peers speaking from the per-peer rms (threshold 15)", () => {
    frame({ alice: 14, bob: 15 });
    expect(peerSpeakingMap.value).toEqual({ bob: true });
    expect(peerMediaStates.get("alice")?.audioOffsetUs).toBe(5_000);
  });

  it("ignores peers that already left", () => {
    frame({ carol: 200 });
    expect(peerMediaStates.has("carol")).toBe(false);
    expect(peerSpeakingMap.value).toEqual({});
  });

  it("debounces quiet frames and decays a peer that drops out of the mix", async () => {
    startActiveSpeakerDetection();
    await talk(200, { alice: 120, bob: 120 });
    // Alice goes quiet but stays in the mix; Bob vanishes (silence sends nothing).
    await talk(100, { alice: 3 });
    expect(peerSpeakingMap.value).toEqual({ alice: true, bob: true });
    await talk(600, { alice: 3 });
    expect(peerSpeakingMap.value).toEqual({});
  });

  it("picks the sustained loudest speaker as active speaker", async () => {
    startActiveSpeakerDetection();
    await talk(700, { alice: 40 });
    expect(activeSpeaker.value).toBe("alice");
    // Bob louder and talking long enough takes over.
    await talk(900, { alice: 40, bob: 200 });
    expect(activeSpeaker.value).toBe("bob");
  });

  it("has no A/V sync reference without a running playback context", () => {
    frame({ alice: 100 });
    expect(getPeerAudioPlayoutUs("alice")).toBeNull();
  });
});
