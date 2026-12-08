//! Media between the network and the localhost media WebSocket.
//!
//! Receive side: peer audio is decoded and mixed into one stream, (raw or
//! JPEG) video is forwarded per peer, all to `media_ws`; nothing is decoded
//! at all while no WebSocket client is attached.
//! Send side: client frames from `media_ws` are encoded (off the async
//! workers) and sent through the current node's connection manager, and the
//! client is told which simulcast layers to produce (`MSG_LAYER_DEMAND`).

use std::collections::{hash_map::Entry, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, mpsc};

use crate::audio_mixer::AudioMixer;
use crate::codec::{self, AudioCodecState, AudioDecoder, VideoCodecState};
use crate::connection::ConnectionManager;
use crate::media_ws::{self, ClientMedia, MediaWsServer};
use crate::messages::{AudioPacket, VideoPacket};
use crate::state::SharedRuntime;

/// A backward jump larger than this can't be reordering (datagrams arrive at
/// most a few packets out of order); the sender's counter restarted.
const AUDIO_SEQUENCE_RESTART_THRESHOLD: u16 = 64;
/// Packets held while waiting for a missing one before declaring it lost.
const AUDIO_REORDER_DEPTH: usize = 2;
/// ... or this long, whichever comes first (DTX makes packets sparse).
const AUDIO_REORDER_MAX_HOLD: Duration = Duration::from_millis(60);
const AUDIO_FRAME_MS: u64 = 20;
/// Per-peer queue into a JPEG fallback worker.
const VIDEO_WORKER_QUEUE: usize = 8;
const VIDEO_WORKER_IDLE: Duration = Duration::from_secs(10);

/// One audio packet released by the reorder buffer, with how many packets
/// before it were declared lost (to conceal with FEC/PLC).
#[derive(Debug, Clone, PartialEq)]
pub struct ReleasedAudio {
    pub lost_before: u16,
    pub sequence: u16,
    pub timestamp_ms: u64,
    pub payload: Vec<u8>,
}

#[derive(Debug)]
struct HeldAudio {
    sequence: u16,
    timestamp_ms: u64,
    payload: Vec<u8>,
    arrived: Instant,
}

/// Tiny per-peer reorder buffer: a packet that arrives ahead of a gap is held
/// for up to `AUDIO_REORDER_DEPTH` packets / `AUDIO_REORDER_MAX_HOLD`, so a
/// datagram that is merely late (reordered by the network) is played in
/// order instead of being concealed with PLC and then dropped.
#[derive(Debug, Default)]
pub struct AudioReorderBuffer {
    expected: Option<u16>,
    held: Vec<HeldAudio>,
}

impl AudioReorderBuffer {
    fn distance(&self, sequence: u16) -> u16 {
        sequence.wrapping_sub(self.expected.unwrap_or(sequence))
    }

    pub fn push(&mut self, sequence: u16, timestamp_ms: u64, payload: Vec<u8>, now: Instant) -> Vec<ReleasedAudio> {
        let mut out = Vec::new();
        let Some(expected) = self.expected else {
            self.expected = Some(sequence.wrapping_add(1));
            out.push(ReleasedAudio {
                lost_before: 0,
                sequence,
                timestamp_ms,
                payload,
            });
            return out;
        };
        let ahead = sequence.wrapping_sub(expected);
        if ahead >= 0x8000 {
            // Behind the play point.
            let behind = expected.wrapping_sub(sequence);
            if behind > AUDIO_SEQUENCE_RESTART_THRESHOLD {
                // Sender restarted its counter: new stream, no gap.
                self.held.clear();
                self.expected = Some(sequence.wrapping_add(1));
                out.push(ReleasedAudio {
                    lost_before: 0,
                    sequence,
                    timestamp_ms,
                    payload,
                });
            }
            // Otherwise a duplicate or a packet whose slot was already
            // concealed: drop it.
            return out;
        }
        if ahead == 0 {
            out.push(ReleasedAudio {
                lost_before: 0,
                sequence,
                timestamp_ms,
                payload,
            });
            self.expected = Some(sequence.wrapping_add(1));
            self.drain_contiguous(&mut out);
            return out;
        }
        if ahead > AUDIO_SEQUENCE_RESTART_THRESHOLD {
            // A long gap won't be filled by reordering: release everything.
            self.held.clear();
            self.expected = Some(sequence.wrapping_add(1));
            out.push(ReleasedAudio {
                lost_before: ahead,
                sequence,
                timestamp_ms,
                payload,
            });
            return out;
        }
        if !self.held.iter().any(|h| h.sequence == sequence) {
            self.held.push(HeldAudio {
                sequence,
                timestamp_ms,
                payload,
                arrived: now,
            });
            let expected_now = expected;
            self.held
                .sort_by_key(|h| h.sequence.wrapping_sub(expected_now));
        }
        while self.held.len() > AUDIO_REORDER_DEPTH {
            self.release_front(&mut out);
        }
        out
    }

    /// Releases held packets whose wait for the gap before them expired.
    pub fn flush_expired(&mut self, now: Instant) -> Vec<ReleasedAudio> {
        let mut out = Vec::new();
        while self
            .held
            .first()
            .is_some_and(|h| now.duration_since(h.arrived) >= AUDIO_REORDER_MAX_HOLD)
        {
            self.release_front(&mut out);
        }
        out
    }

    fn release_front(&mut self, out: &mut Vec<ReleasedAudio>) {
        if self.held.is_empty() {
            return;
        }
        let front = self.held.remove(0);
        let lost = self.distance(front.sequence);
        self.expected = Some(front.sequence.wrapping_add(1));
        out.push(ReleasedAudio {
            lost_before: lost,
            sequence: front.sequence,
            timestamp_ms: front.timestamp_ms,
            payload: front.payload,
        });
        self.drain_contiguous(out);
    }

    fn drain_contiguous(&mut self, out: &mut Vec<ReleasedAudio>) {
        while let Some(pos) = self
            .held
            .iter()
            .position(|h| Some(h.sequence) == self.expected)
        {
            let next = self.held.remove(pos);
            self.expected = Some(next.sequence.wrapping_add(1));
            out.push(ReleasedAudio {
                lost_before: 0,
                sequence: next.sequence,
                timestamp_ms: next.timestamp_ms,
                payload: next.payload,
            });
        }
    }

    pub fn has_held(&self) -> bool {
        !self.held.is_empty()
    }
}

/// Selective decode at 5+ peers: only the loudest speakers are decoded. A
/// peer we have no energy estimate for yet is always let through (checked
/// before its first estimate is recorded — recording first made every
/// newcomer look "known but quiet" and muted it).
#[derive(Debug, Default)]
pub struct SpeakerSelector {
    energy: HashMap<String, f32>,
    top: HashSet<String>,
    last_update: Option<Instant>,
}

impl SpeakerSelector {
    pub const MIN_PEERS: usize = 5;
    const TOP_SPEAKERS: usize = 3;

    /// Records a packet and returns whether it should be decoded.
    pub fn admit(&mut self, peer_id: &str, payload_len: usize, active_peers: usize, now: Instant) -> bool {
        let is_new = !self.energy.contains_key(peer_id);
        // Payload size is a cheap energy proxy (no decode); EWMA-smoothed so
        // one large packet can't displace a genuinely loud speaker.
        let prev = self.energy.get(peer_id).copied().unwrap_or(0.0);
        self.energy
            .insert(peer_id.to_string(), 0.3 * payload_len as f32 + 0.7 * prev);
        if active_peers < Self::MIN_PEERS {
            return true;
        }
        if self
            .last_update
            .is_none_or(|at| now.duration_since(at) >= Duration::from_millis(200))
        {
            self.last_update = Some(now);
            let mut ranked: Vec<(&String, &f32)> = self.energy.iter().collect();
            ranked.sort_by(|a, b| b.1.partial_cmp(a.1).unwrap_or(std::cmp::Ordering::Equal));
            self.top = ranked
                .into_iter()
                .take(Self::TOP_SPEAKERS)
                .map(|(id, _)| id.clone())
                .collect();
        }
        is_new || self.top.is_empty() || self.top.contains(peer_id)
    }

    pub fn forget(&mut self, peer_id: &str) {
        self.energy.remove(peer_id);
        self.top.remove(peer_id);
    }
}

pub async fn current_conn_manager(runtime: &SharedRuntime) -> Option<Arc<ConnectionManager>> {
    runtime
        .read()
        .await
        .as_ref()
        .map(|rt| rt.handles.conn_manager.clone())
}

#[derive(Clone)]
pub struct MediaContext {
    pub media_ws: Arc<MediaWsServer>,
    pub audio_codec: Arc<AudioCodecState>,
    pub video_codec: Arc<VideoCodecState>,
    pub video_handle: tokio::runtime::Handle,
    pub runtime: SharedRuntime,
}

#[derive(Default)]
struct AudioPeerState {
    reorder: AudioReorderBuffer,
    last_active: Option<Instant>,
    connection_id: Option<usize>,
}

/// Decodes inbound audio (only while a media WebSocket client is attached)
/// into the mixer and sends one mixed `0x16` frame per 20 ms while anyone
/// is talking.
pub fn spawn_audio_forwarder(ctx: MediaContext, audio_tx: broadcast::Sender<AudioPacket>) {
    let mut audio_rx = audio_tx.subscribe();
    tokio::spawn(async move {
        let mut peers: HashMap<String, AudioPeerState> = HashMap::new();
        let mut speakers = SpeakerSelector::default();
        let mut mixer = AudioMixer::default();
        let mut last_prune = Instant::now();
        let mut flush_tick = tokio::time::interval(Duration::from_millis(AUDIO_FRAME_MS));
        // Every tick plays exactly one 20 ms frame: catch up after a stall
        // instead of skipping, so playback keeps pace with arrival.
        flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
        let mix_epoch = flush_tick.tick().await;
        loop {
            tokio::select! {
                received = audio_rx.recv() => match received {
                    Ok(packet) => {
                        if !ctx.media_ws.has_clients() {
                            // Nobody is listening: no decode at all.
                            if !peers.is_empty() {
                                peers.clear();
                                speakers = SpeakerSelector::default();
                                mixer = AudioMixer::default();
                                ctx.audio_codec.decoders.lock().await.clear();
                            }
                            continue;
                        }
                        let now = Instant::now();
                        if now.duration_since(last_prune) >= Duration::from_secs(5) {
                            last_prune = now;
                            let stale: Vec<String> = peers
                                .iter()
                                .filter(|(_, p)| p.last_active.is_some_and(|t| now.duration_since(t) >= Duration::from_secs(10)))
                                .map(|(k, _)| k.clone())
                                .collect();
                            for peer_id in stale {
                                peers.remove(&peer_id);
                                speakers.forget(&peer_id);
                                mixer.remove_peer(&peer_id);
                                ctx.audio_codec.remove_peer_decoders(&peer_id).await;
                            }
                        }
                        let peer_id = packet.peer_id.clone();
                        let state = peers.entry(peer_id.clone()).or_default();
                        state.last_active = Some(now);
                        // A reconnect restarts the sender's sequence counter
                        // and Opus stream.
                        if state.connection_id.is_some_and(|id| id != packet.connection_id) {
                            state.reorder = AudioReorderBuffer::default();
                            mixer.remove_peer(&peer_id);
                            ctx.audio_codec.remove_peer_decoders(&peer_id).await;
                        }
                        state.connection_id = Some(packet.connection_id);
                        let released = state.reorder.push(packet.sequence, packet.timestamp_ms, packet.payload, now);
                        let active = peers.len();
                        decode_into_mixer(&ctx, &peer_id, released, &mut speakers, active, now, &mut mixer).await;
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!("Audio forwarder lagged by {n} frames");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                at = flush_tick.tick() => {
                    if peers.is_empty() || !ctx.media_ws.has_clients() {
                        continue;
                    }
                    let now = Instant::now();
                    let active = peers.len();
                    let expired: Vec<(String, Vec<ReleasedAudio>)> = peers
                        .iter_mut()
                        .filter(|(_, p)| p.reorder.has_held())
                        .map(|(id, p)| (id.clone(), p.reorder.flush_expired(now)))
                        .filter(|(_, r)| !r.is_empty())
                        .collect();
                    for (peer_id, released) in expired {
                        decode_into_mixer(&ctx, &peer_id, released, &mut speakers, active, now, &mut mixer).await;
                    }
                    let mix_ts_us = at.duration_since(mix_epoch).as_micros() as u64;
                    if let Some(frame) = mixer.tick(mix_ts_us).and_then(|f| media_ws::pack_audio_mixed_out(&f)) {
                        ctx.media_ws.send(frame);
                    }
                }
            }
        }
    });
}

async fn decode_into_mixer(
    ctx: &MediaContext,
    peer_id: &str,
    released: Vec<ReleasedAudio>,
    speakers: &mut SpeakerSelector,
    active_peers: usize,
    now: Instant,
    mixer: &mut AudioMixer,
) {
    for packet in released {
        if !speakers.admit(peer_id, packet.payload.len(), active_peers, now) {
            continue;
        }
        // Decode under the decoders lock, mix after releasing it.
        let frames: Vec<Vec<i16>> = {
            let mut decoders = ctx.audio_codec.decoders.lock().await;
            let decoder = match decoders.entry(peer_id.to_string()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => match AudioDecoder::new() {
                    Ok(decoder) => entry.insert(decoder),
                    Err(e) => {
                        tracing::warn!("Opus decoder init failed for {peer_id}: {e}");
                        continue;
                    }
                },
            };
            let mut frames = Vec::with_capacity(3);
            if packet.lost_before > 0 {
                // In-band FEC can only rebuild the frame right before this
                // packet; step PLC through earlier gaps (capped).
                for _ in 0..(packet.lost_before - 1).min(2) {
                    if let Some(pcm) = decoder.decode(&[], true) {
                        frames.push(pcm);
                    }
                }
                if let Some(pcm) = decoder.decode(&packet.payload, true) {
                    frames.push(pcm);
                }
            }
            if let Some(pcm) = decoder.decode(&packet.payload, false) {
                frames.push(pcm);
            }
            frames
        };
        let total = frames.len() as u64;
        for (i, pcm) in frames.into_iter().enumerate() {
            // Concealment frames precede the real one: back-date them.
            let ts_ms = packet
                .timestamp_ms
                .saturating_sub(AUDIO_FRAME_MS * (total - 1 - i as u64));
            mixer.push(peer_id, ts_ms * 1000, pcm);
        }
    }
}

/// Forwards inbound video: raw H.264 (`0x12`) for WebCodecs clients, or
/// per-peer decode → JPEG (`0x13`) workers otherwise. Nothing runs while no
/// client is attached.
pub fn spawn_video_forwarder(ctx: MediaContext, video_tx: broadcast::Sender<VideoPacket>) {
    let mut video_rx = video_tx.subscribe();
    tokio::spawn(async move {
        // Peers whose chain is broken (lag, dropped queue slot, mode switch,
        // client attach): skip deltas until a keyframe comes through.
        let mut resync: HashSet<String> = HashSet::new();
        let mut workers: HashMap<String, mpsc::Sender<VideoPacket>> = HashMap::new();
        let mut had_clients = false;
        let mut last_webcodecs = None;
        loop {
            match video_rx.recv().await {
                Ok(packet) => {
                    if !ctx.media_ws.has_clients() {
                        if had_clients {
                            had_clients = false;
                            workers.clear();
                            resync.clear();
                        }
                        continue;
                    }
                    let webcodecs = ctx.media_ws.webcodecs_receive_enabled();
                    if !had_clients || last_webcodecs != Some(webcodecs) {
                        // Fresh decoder on the other end: wait for a keyframe.
                        had_clients = true;
                        last_webcodecs = Some(webcodecs);
                        if let Some(conn) = current_conn_manager(&ctx.runtime).await {
                            resync.extend(conn.peer_ids().await);
                        }
                    }
                    let keyframe = codec::is_keyframe(&packet.payload);
                    if keyframe {
                        resync.remove(&packet.peer_id);
                    } else if resync.contains(&packet.peer_id) {
                        continue;
                    }
                    let ts_us = packet.timestamp_ms * 1000;
                    if webcodecs {
                        if let Some(frame) =
                            media_ws::pack_h264_out(&packet.peer_id, ts_us, keyframe, &packet.payload)
                        {
                            ctx.media_ws.send(frame);
                        }
                        continue;
                    }
                    let peer_id = packet.peer_id.clone();
                    let sender = workers
                        .entry(peer_id.clone())
                        .or_insert_with(|| spawn_jpeg_worker(&ctx, peer_id.clone()));
                    match sender.try_send(packet) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            // The decoder fell behind: its chain breaks here.
                            resync.insert(peer_id.clone());
                            request_keyframes(&ctx).await;
                        }
                        Err(mpsc::error::TrySendError::Closed(packet)) => {
                            // Worker idled out; start a fresh one (needs a keyframe).
                            let sender = spawn_jpeg_worker(&ctx, peer_id.clone());
                            if packet_is_keyframe(&packet) {
                                let _ = sender.try_send(packet);
                            } else {
                                resync.insert(peer_id.clone());
                                request_keyframes(&ctx).await;
                            }
                            workers.insert(peer_id, sender);
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("Video forwarder lagged by {n} frames");
                    if let Some(conn) = current_conn_manager(&ctx.runtime).await {
                        resync.extend(conn.peer_ids().await);
                    }
                    request_keyframes(&ctx).await;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

fn packet_is_keyframe(packet: &VideoPacket) -> bool {
    codec::is_keyframe(&packet.payload)
}

async fn request_keyframes(ctx: &MediaContext) {
    if let Some(conn) = current_conn_manager(&ctx.runtime).await {
        tokio::spawn(async move { conn.request_keyframes_from_all_peers().await });
    }
}

/// One decoder per peer on the video runtime, so peers decode concurrently
/// instead of queueing behind a single global decoder lock.
fn spawn_jpeg_worker(ctx: &MediaContext, peer_id: String) -> mpsc::Sender<VideoPacket> {
    let (tx, mut rx) = mpsc::channel::<VideoPacket>(VIDEO_WORKER_QUEUE);
    let media_ws = ctx.media_ws.clone();
    ctx.video_handle.spawn(async move {
        let mut decoder = match codec::VideoDecoder::new() {
            Ok(decoder) => decoder,
            Err(e) => {
                tracing::warn!("H264 decoder init failed for {peer_id}: {e}");
                return;
            }
        };
        while let Ok(Some(packet)) = tokio::time::timeout(VIDEO_WORKER_IDLE, rx.recv()).await {
            let jpeg = tokio::task::block_in_place(|| {
                decoder
                    .decode_rgba(&packet.payload)
                    .and_then(|(rgba, w, h)| codec::encode_jpeg(&rgba, w, h, 70).map(|j| (j, w, h)))
            });
            if let Some((jpeg, width, height)) = jpeg {
                if let Some(frame) =
                    media_ws::pack_jpeg_out(&peer_id, packet.timestamp_ms * 1000, width, height, &jpeg)
                {
                    media_ws.send(frame);
                }
            }
        }
    });
    tx
}

/// Encodes client PCM (`0x01`) on the blocking pool and sends it to peers.
pub fn spawn_client_audio_router(ctx: MediaContext, mut rx: mpsc::Receiver<ClientMedia>) {
    tokio::spawn(async move {
        while let Some(media) = rx.recv().await {
            let ClientMedia::Audio { ts_us, pcm } = media else {
                continue;
            };
            let Some(conn) = current_conn_manager(&ctx.runtime).await else {
                continue;
            };
            if !conn.has_peers().await {
                crate::media_stats::bump(&crate::media_stats::STATS.audio_skipped_no_peers);
                continue;
            }
            let codec = ctx.audio_codec.clone();
            let encoded = tokio::task::spawn_blocking(move || {
                codec
                    .encoder
                    .blocking_lock()
                    .as_mut()
                    .and_then(|encoder| encoder.encode(&pcm))
            })
            .await
            .ok()
            .flatten();
            if let Some(encoded) = encoded {
                if !codec::is_dtx_frame(&encoded) {
                    conn.send_audio_to_all(&encoded, ts_us / 1000).await;
                }
            }
        }
    });
}

/// Tells the client which layers to encode and which need an IDR, when
/// that changed (or always with `force_report`). Nothing is consumed while
/// no client is attached.
pub async fn sync_layer_demand(conn: &ConnectionManager, media_ws: &MediaWsServer, force_report: bool) {
    if !media_ws.has_clients() {
        return;
    }
    if let Some(demand) = conn.take_layer_demand(force_report).await {
        media_ws.send_layer_demand(demand);
    }
}

/// Sends client video (`0x02` pre-encoded, `0x03` RGBA encoded here) on its
/// simulcast layer, and keeps the client's layer demand current.
pub fn spawn_client_video_router(ctx: MediaContext, mut rx: mpsc::Receiver<ClientMedia>) {
    tokio::spawn(async move {
        while let Some(media) = rx.recv().await {
            let Some(conn) = current_conn_manager(&ctx.runtime).await else {
                continue;
            };
            match media {
                ClientMedia::RequestKeyframes => {
                    let peers = conn.clone();
                    tokio::spawn(async move { peers.request_keyframes_from_all_peers().await });
                    // A (re)attached client needs the current layer demand.
                    sync_layer_demand(&conn, &ctx.media_ws, true).await;
                }
                ClientMedia::EncodedVideo { ts_us, layer, data } => {
                    if !conn.has_peers().await {
                        continue;
                    }
                    conn.send_video_frame_layer(layer, data.into(), ts_us / 1000).await;
                    sync_layer_demand(&conn, &ctx.media_ws, false).await;
                }
                ClientMedia::RawVideo {
                    width,
                    height,
                    force_keyframe,
                    layer,
                    ts_us,
                    rgba,
                } => {
                    if !conn.has_peers().await {
                        continue;
                    }
                    let codec = ctx.video_codec.clone();
                    let encoded = ctx
                        .video_handle
                        .spawn_blocking(move || {
                            codec.encode_blocking(layer, &rgba, width as u32, height as u32, force_keyframe)
                        })
                        .await
                        .ok()
                        .flatten();
                    if let Some(encoded) = encoded {
                        conn.send_video_frame_layer(layer, encoded.into(), ts_us / 1000).await;
                    }
                    sync_layer_demand(&conn, &ctx.media_ws, false).await;
                }
                ClientMedia::Audio { .. } => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(buf: &mut AudioReorderBuffer, seq: u16, now: Instant) -> Vec<(u16, u16)> {
        buf.push(seq, seq as u64 * 20, vec![seq as u8], now)
            .into_iter()
            .map(|r| (r.sequence, r.lost_before))
            .collect()
    }

    #[test]
    fn in_order_packets_pass_straight_through() {
        let mut buf = AudioReorderBuffer::default();
        let now = Instant::now();
        assert_eq!(push(&mut buf, 10, now), vec![(10, 0)]);
        assert_eq!(push(&mut buf, 11, now), vec![(11, 0)]);
        assert!(!buf.has_held());
    }

    #[test]
    fn a_late_packet_within_two_is_reordered_not_concealed() {
        let mut buf = AudioReorderBuffer::default();
        let now = Instant::now();
        push(&mut buf, 1, now);
        // 3 arrives before 2: held.
        assert_eq!(push(&mut buf, 3, now), vec![]);
        // 2 arrives: both released in order, no loss.
        assert_eq!(push(&mut buf, 2, now), vec![(2, 0), (3, 0)]);
    }

    #[test]
    fn a_real_loss_is_declared_after_the_depth_is_exceeded() {
        let mut buf = AudioReorderBuffer::default();
        let now = Instant::now();
        push(&mut buf, 1, now);
        assert_eq!(push(&mut buf, 3, now), vec![]);
        assert_eq!(push(&mut buf, 4, now), vec![]);
        // Third packet past the hole: 2 is given up on (one lost before 3).
        assert_eq!(push(&mut buf, 5, now), vec![(3, 1), (4, 0), (5, 0)]);
        // 2 finally shows up: its slot was concealed, drop it.
        assert_eq!(push(&mut buf, 2, now), vec![]);
    }

    #[test]
    fn held_packets_flush_after_the_hold_time() {
        let mut buf = AudioReorderBuffer::default();
        let start = Instant::now();
        push(&mut buf, 1, start);
        assert_eq!(push(&mut buf, 3, start), vec![]);
        assert!(buf.flush_expired(start + Duration::from_millis(10)).is_empty());
        let released: Vec<_> = buf
            .flush_expired(start + AUDIO_REORDER_MAX_HOLD)
            .into_iter()
            .map(|r| (r.sequence, r.lost_before))
            .collect();
        assert_eq!(released, vec![(3, 1)]);
    }

    #[test]
    fn duplicates_wraparound_and_restarts() {
        let mut buf = AudioReorderBuffer::default();
        let now = Instant::now();
        push(&mut buf, u16::MAX, now);
        assert_eq!(push(&mut buf, 0, now), vec![(0, 0)], "wraps");
        assert_eq!(push(&mut buf, 0, now), vec![], "duplicate");
        push(&mut buf, 1, now);
        // Counter restart (reconnect): far behind = new stream.
        let mut fresh = AudioReorderBuffer::default();
        push(&mut fresh, 1000, now);
        assert_eq!(push(&mut fresh, 0, now), vec![(0, 0)]);
        // A long forward jump is released at once with its loss count.
        assert_eq!(push(&mut fresh, 200, now), vec![(200, 199)]);
    }

    #[test]
    fn selective_decode_lets_newcomers_through_at_five_peers() {
        let mut sel = SpeakerSelector::default();
        let now = Instant::now();
        // Four loud established peers + one quiet one.
        for _ in 0..10 {
            for p in ["a", "b", "c", "d"] {
                sel.admit(p, 200, 5, now);
            }
            sel.admit("quiet", 10, 5, now);
        }
        let later = now + Duration::from_millis(300);
        assert!(!sel.admit("quiet", 10, 5, later), "known quiet peer skipped");
        // A brand-new peer must be decoded on its first packet even though
        // the top set is full (the old guard checked after inserting).
        assert!(sel.admit("newcomer", 10, 5, later));
        // Below five peers everything is decoded.
        assert!(sel.admit("quiet", 10, 4, later));
    }
}
