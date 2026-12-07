import { handleIncomingPcm, playbackContextState } from "./audioPlayback";
import {
  acquireMediaWs,
  releaseMediaWs,
  mediaWsOpen,
  setMediaWsMessageHandler,
  setReceiveWebCodecs,
  waitForMediaWsOpen,
} from "./mediaWs";
import { handleIncomingVideoFrame, handleRawNalu, supportsWebCodecsDecode } from "./receiveVideo";
import { ensureReceiveRun, peerMediaStates, resetRxStats, rxStats } from "./shared";
import type { ServerMessage } from "./wsFraming";

// Rust → WebView media: decoded PCM (0x11), raw H.264 (0x12) or JPEG (0x13)
// frames over the shared localhost media WebSocket (see mediaWs.ts).

const OPEN_TIMEOUT_MS = 3000;

const STATS_INTERVAL_MS = 5000;
let statsTimer: ReturnType<typeof setInterval> | null = null;

function logStats() {
  const s = rxStats;
  console.info(
    `[stats] rx audio=${s.audio} played=${s.audioPlayed} h264=${s.h264} jpeg=${s.jpeg} drawn=${s.videoDrawn}`
      + ` ctx=${playbackContextState()} ws=${mediaWsOpen() ? "open" : "closed"} peers=${peerMediaStates.size}`,
  );
  resetRxStats();
}

function dispatch(message: Exclude<ServerMessage, { kind: "keyframe-requested" }>) {
  rxStats[message.kind]++;
  switch (message.kind) {
    case "audio":
      handleIncomingPcm(message.peerId, message.tsUs, message.pcm);
      return;
    case "h264":
      handleRawNalu(message.peerId, message.tsUs, message.keyframe, message.data);
      return;
    case "jpeg": {
      const peerState = peerMediaStates.get(message.peerId);
      if (peerState?.videoPaused) return;
      handleIncomingVideoFrame(message.peerId, message.tsUs, message.width, message.height, message.jpeg)
        .catch(() => {});
    }
  }
}

/** Attaches the receive side to the media WebSocket. Doesn't fail the call
 *  when the socket isn't up yet: it keeps reconnecting in the background. */
export async function setupReceiveBridge(token: number) {
  const webCodecs = await supportsWebCodecsDecode();
  ensureReceiveRun(token);
  setMediaWsMessageHandler(dispatch);
  resetRxStats();
  if (statsTimer) clearInterval(statsTimer);
  statsTimer = setInterval(logStats, STATS_INTERVAL_MS);
  // Sent now if already open (capture may hold the socket), else on open.
  setReceiveWebCodecs(webCodecs);
  acquireMediaWs("receive");
  const open = await waitForMediaWsOpen(OPEN_TIMEOUT_MS);
  ensureReceiveRun(token);
  if (!open) console.warn("[transport] Media WebSocket not open yet; retrying in the background");
}

/** WebCodecs decoding turned out unusable: have Rust decode to JPEG (it
 *  requests fresh keyframes from every peer on the mode switch). */
export function fallBackToJpegReceive() {
  setReceiveWebCodecs(false);
}

export function teardownReceiveBridge() {
  if (statsTimer) clearInterval(statsTimer);
  statsTimer = null;
  setMediaWsMessageHandler(null);
  releaseMediaWs("receive");
}
