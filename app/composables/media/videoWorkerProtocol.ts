// Messages between receiveVideo.ts and videoWorker.ts. Byte payloads are
// transferred (`buf`, the whole WebSocket message) and sliced by offset.

export type VideoWorkerRequest =
  | { type: "probe" }
  /** `canvas` comes along the first time `canvasId` is attached only:
   *  an element can be transferred once, the worker keeps it until release. */
  | { type: "attach"; peerId: string; canvasId: number; canvas?: OffscreenCanvas }
  | { type: "detach"; peerId: string }
  | { type: "release"; canvasId: number }
  | {
    type: "h264";
    peerId: string;
    tsUs: number;
    key: boolean;
    buf: ArrayBuffer;
    offset: number;
    length: number;
    /** Peer audio playout (sender µs) at wall time `syncAt` (ms), or null. */
    playoutUs: number | null;
    syncAt: number;
  }
  | {
    type: "jpeg";
    peerId: string;
    tsUs: number;
    width: number;
    height: number;
    buf: ArrayBuffer;
    offset: number;
    length: number;
  }
  | { type: "destroy"; peerId: string }
  | { type: "destroy-all" }
  | { type: "resync"; peerId: string };

export type VideoWorkerEvent =
  | { type: "probe"; webCodecs: boolean }
  | { type: "error"; peerId: string; reason: string; notSupported: boolean }
  | { type: "need-keyframe"; peerId: string }
  | { type: "drawn"; count: number };
