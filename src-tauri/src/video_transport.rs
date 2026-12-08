//! Video transport.
//!
//! Peers that advertised `Capabilities { gop_video }` get GOP streams: a
//! keyframe opens a fresh uni-stream `[STREAM_VIDEO_GOP]`, then every frame is
//! `[frame_len u32 BE][seq u32 BE][timestamp_ms u64 BE][annex-b payload]`
//! (`frame_len` = 12 + payload). A long GOP rolls into a continuation stream
//! every `GOP_SEGMENT_MAX_AGE`: QUIC reports delivery only per stream
//! (`stopped()` after `finish()`), and without that signal a backlog could
//! hide in the 2 MiB stream window. 0.14.x peers get one frame per stream:
//! `[STREAM_VIDEO][seq u32 BE][timestamp_ms u64 BE][annex-b payload]`.
//!
//! Every stream must be acknowledged within its delivery deadline or it is
//! reset, so video latency stays bounded instead of queueing behind a slow
//! path. Streams can complete out of order and an abandoned one leaves a hole
//! — [`VideoReorderBuffer`] on the receiver restores order and only ever hands
//! the decoder an unbroken reference chain (anything after a hole waits for
//! the next keyframe).

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use iroh::endpoint::{Connection, SendStream};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::Notify;

use crate::messages::{STREAM_VIDEO, STREAM_VIDEO_GOP};

pub const VIDEO_FRAME_HEADER_LEN: usize = 4 + 8;
/// Upper bound for one encoded frame's payload; anything larger is refused.
/// Generous for our profiles (a 1280x720 keyframe is ~100 KiB).
pub const MAX_VIDEO_FRAME_BYTES: usize = 1024 * 1024;

/// Per-frame streams (0.14.x peers) written but not yet acknowledged; beyond
/// this the path can't keep up and newer frames are skipped (the quality
/// controller then steps the peer down).
const MAX_IN_FLIGHT_FRAMES: usize = 10;
/// GOP segments open or awaiting acknowledgement.
const MAX_IN_FLIGHT_SEGMENTS: usize = 3;
const GOP_SEGMENT_MAX_AGE: Duration = Duration::from_millis(500);
/// Frames waiting for the writer: absorbs 20–40 ms bursts; overflowing it
/// breaks the chain.
const WRITER_QUEUE_LEN: usize = 3;
/// A frame not acknowledged within this window is abandoned (stream reset).
const DELTA_DELIVERY_DEADLINE: Duration = Duration::from_millis(1200);
/// Keyframes are several times larger than deltas; give them longer.
const KEYFRAME_DELIVERY_DEADLINE: Duration = Duration::from_millis(2500);
/// Receiver: a frame (per-frame stream, or the next frame of a GOP stream)
/// must arrive within this long. The sender abandons (resets) anything past
/// its delivery deadline, so this only bites a peer that stalls a stream
/// deliberately to pin memory.
pub const VIDEO_FRAME_READ_TIMEOUT: Duration =
    KEYFRAME_DELIVERY_DEADLINE.saturating_add(Duration::from_millis(1500));
/// A frame that waited this long for in-flight capacity is too stale to send.
const MAX_QUEUED_FRAME_AGE: Duration = Duration::from_millis(500);
const STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(3);

/// Receiver: how long a later frame may wait for a missing earlier one before
/// the hole is declared permanent.
const REORDER_GAP_TIMEOUT: Duration = Duration::from_millis(300);
/// Receiver: cap on frames held back while waiting for a hole to fill.
const REORDER_MAX_HELD: usize = 8;

/// A whole per-frame (`STREAM_VIDEO`) stream, as two zero-copy chunks.
fn legacy_frame_chunks(seq: u32, frame: &PendingVideoFrame) -> [Bytes; 2] {
    let mut header = [0u8; 1 + VIDEO_FRAME_HEADER_LEN];
    header[0] = STREAM_VIDEO;
    header[1..5].copy_from_slice(&seq.to_be_bytes());
    header[5..].copy_from_slice(&frame.timestamp_ms.to_be_bytes());
    [Bytes::copy_from_slice(&header), frame.payload.clone()]
}

/// One frame of a GOP stream, as two zero-copy chunks.
fn gop_frame_chunks(seq: u32, frame: &PendingVideoFrame) -> [Bytes; 2] {
    let frame_len = (VIDEO_FRAME_HEADER_LEN + frame.payload.len()) as u32;
    let mut header = [0u8; 4 + VIDEO_FRAME_HEADER_LEN];
    header[..4].copy_from_slice(&frame_len.to_be_bytes());
    header[4..8].copy_from_slice(&seq.to_be_bytes());
    header[8..].copy_from_slice(&frame.timestamp_ms.to_be_bytes());
    [Bytes::copy_from_slice(&header), frame.payload.clone()]
}

/// Parses a frame body (`[seq][timestamp_ms][payload]`).
pub fn decode_video_frame(body: &[u8]) -> Option<(u32, u64, &[u8])> {
    if body.len() <= VIDEO_FRAME_HEADER_LEN {
        return None;
    }
    let seq = u32::from_be_bytes(body[..4].try_into().ok()?);
    let timestamp_ms = u64::from_be_bytes(body[4..12].try_into().ok()?);
    Some((seq, timestamp_ms, &body[VIDEO_FRAME_HEADER_LEN..]))
}

/// Reads the next frame body of a GOP stream (after its type byte); `None`
/// once the stream ends cleanly. A reset or malformed length is an error.
pub async fn read_gop_frame<R: AsyncRead + Unpin>(recv: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match recv.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len <= VIDEO_FRAME_HEADER_LEN || len > VIDEO_FRAME_HEADER_LEN + MAX_VIDEO_FRAME_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad video frame length"));
    }
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await?;
    Ok(Some(body))
}

// ── Receiver ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedVideoFrame {
    pub seq: u32,
    pub timestamp_ms: u64,
    pub is_keyframe: bool,
    pub payload: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct ReorderOutput {
    /// Frames safe to decode, in order.
    pub ready: Vec<ReceivedVideoFrame>,
    /// The chain is broken; the sender should be asked for a keyframe.
    pub need_keyframe: bool,
}

pub struct VideoReorderBuffer {
    /// Next sequence number that continues the current reference chain.
    expected: Option<u32>,
    held: BTreeMap<u32, ReceivedVideoFrame>,
    gap_since: Option<Instant>,
}

impl Default for VideoReorderBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoReorderBuffer {
    pub fn new() -> Self {
        Self {
            expected: None,
            held: BTreeMap::new(),
            gap_since: None,
        }
    }

    pub fn push(&mut self, frame: ReceivedVideoFrame, now: Instant) -> ReorderOutput {
        let mut out = ReorderOutput::default();
        match self.expected {
            // No chain yet (fresh, or after a hole): only a keyframe can start one.
            None => {
                if frame.is_keyframe {
                    self.start_chain(frame, now, &mut out);
                } else {
                    // Kept in case its keyframe completes later; bounded by
                    // evicting the oldest, which is least likely to matter.
                    self.held.insert(frame.seq, frame);
                    while self.held.len() > REORDER_MAX_HELD {
                        self.held.pop_first();
                    }
                    out.need_keyframe = true;
                }
            }
            Some(expected) => {
                if frame.seq < expected {
                    // Late duplicate or a frame we already skipped past.
                } else if frame.seq == expected || frame.is_keyframe {
                    // A keyframe ahead of a hole resynchronises immediately.
                    self.start_chain(frame, now, &mut out);
                } else {
                    // Not trimmed here: exceeding the cap means the hole
                    // isn't going to fill, which the check below turns into
                    // a reset + keyframe request. (Trimming would silently
                    // drop the frames right after the hole instead.)
                    self.held.insert(frame.seq, frame);
                    self.gap_since.get_or_insert(now);
                }
            }
        }

        let gap_expired = self
            .gap_since
            .is_some_and(|since| now.duration_since(since) >= REORDER_GAP_TIMEOUT);
        if self.expected.is_some() && (gap_expired || self.held.len() > REORDER_MAX_HELD) {
            // The missing frame isn't coming (the sender abandoned it). Every
            // held delta references it, so drop them and wait for a keyframe.
            self.expected = None;
            self.held.clear();
            self.gap_since = None;
            out.need_keyframe = true;
        }
        out
    }

    fn start_chain(&mut self, frame: ReceivedVideoFrame, now: Instant, out: &mut ReorderOutput) {
        let seq = frame.seq;
        self.held.retain(|&held_seq, _| held_seq > seq);
        out.ready.push(frame);
        let mut next = seq.wrapping_add(1);
        while let Some(frame) = self.held.remove(&next) {
            out.ready.push(frame);
            next = next.wrapping_add(1);
        }
        self.expected = Some(next);
        self.gap_since = if self.held.is_empty() {
            None
        } else {
            Some(now)
        };
    }
}

// ── Sender ────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct PendingVideoFrame {
    pub timestamp_ms: u64,
    /// Shared by every peer's writer (no per-peer copy).
    pub payload: Bytes,
    pub is_keyframe: bool,
    pub queued_at: Instant,
}

impl PendingVideoFrame {
    fn deadline(&self) -> Duration {
        if self.is_keyframe {
            KEYFRAME_DELIVERY_DEADLINE
        } else {
            DELTA_DELIVERY_DEADLINE
        }
    }
}

struct WriterSlot {
    queue: VecDeque<PendingVideoFrame>,
    /// The peer's reference chain is broken (a frame was skipped or lost);
    /// deltas are useless until the next keyframe.
    awaiting_keyframe: bool,
}

/// The GOP stream currently being written.
struct GopSegment {
    stream: SendStream,
    opened: Instant,
    epoch: u32,
    has_keyframe: bool,
}

/// Per-peer outbound video queue plus in-flight accounting for its single
/// writer task.
#[derive(Clone)]
pub struct PeerVideoWriter {
    slot: Arc<StdMutex<WriterSlot>>,
    notify: Arc<Notify>,
    capacity_freed: Arc<Notify>,
    in_flight: Arc<AtomicUsize>,
    /// Shared with the peer entry; set to ask the encoder for a keyframe.
    request_keyframe: Arc<AtomicBool>,
    dropped_frames: Arc<AtomicU32>,
    /// The peer reads `STREAM_VIDEO_GOP`.
    gop_video: Arc<AtomicBool>,
    /// Bumped per keyframe sent: losing a stream of an earlier GOP doesn't
    /// break the current chain.
    gop_epoch: Arc<AtomicU32>,
}

impl PeerVideoWriter {
    pub fn new(request_keyframe: Arc<AtomicBool>) -> Self {
        Self {
            slot: Arc::new(StdMutex::new(WriterSlot {
                queue: VecDeque::with_capacity(WRITER_QUEUE_LEN),
                // A new connection starts with no reference chain.
                awaiting_keyframe: true,
            })),
            notify: Arc::new(Notify::new()),
            capacity_freed: Arc::new(Notify::new()),
            in_flight: Arc::new(AtomicUsize::new(0)),
            request_keyframe,
            dropped_frames: Arc::new(AtomicU32::new(0)),
            gop_video: Arc::new(AtomicBool::new(false)),
            gop_epoch: Arc::new(AtomicU32::new(0)),
        }
    }

    fn lock_slot(&self) -> std::sync::MutexGuard<'_, WriterSlot> {
        self.slot
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// The peer advertised GOP streams; used from its next stream on.
    pub fn enable_gop_video(&self) {
        self.gop_video.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub fn gop_video_enabled(&self) -> bool {
        self.gop_video.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn disable_gop_video(&self) {
        self.gop_video.store(false, Ordering::Release);
    }

    /// Offer a freshly encoded frame. Deltas are only accepted while the
    /// chain is intact and the queue has room; overflowing it drops the
    /// queued deltas (stale by now), so the writer then waits for (and asks
    /// for) a keyframe.
    pub fn enqueue(&self, frame: PendingVideoFrame) {
        let mut slot = self.lock_slot();
        if frame.is_keyframe {
            slot.queue.clear();
            slot.awaiting_keyframe = false;
        } else if slot.awaiting_keyframe {
            self.request_keyframe.store(true, Ordering::Relaxed);
            return;
        } else if slot.queue.len() >= WRITER_QUEUE_LEN {
            let queued = slot.queue.len();
            slot.queue.retain(|f| f.is_keyframe);
            let dropped = queued - slot.queue.len() + 1;
            slot.awaiting_keyframe = true;
            self.request_keyframe.store(true, Ordering::Relaxed);
            self.dropped_frames.fetch_add(dropped as u32, Ordering::Relaxed);
            return;
        }
        slot.queue.push_back(frame);
        drop(slot);
        self.notify.notify_one();
    }

    /// Frames stopped flowing to this peer (paused, suspect, layer switch,
    /// lost frame): the next frame it gets must be a keyframe.
    pub fn mark_gap(&self) {
        let mut slot = self.lock_slot();
        slot.awaiting_keyframe = true;
        slot.queue.retain(|f| f.is_keyframe);
    }

    /// Frames skipped or abandoned since the last call (congestion signal).
    pub fn take_dropped_frames(&self) -> u32 {
        self.dropped_frames.swap(0, Ordering::Relaxed)
    }

    /// A stream of GOP `epoch` was abandoned.
    fn stream_lost(&self, epoch: u32) {
        self.dropped_frames.fetch_add(1, Ordering::Relaxed);
        if epoch == self.gop_epoch.load(Ordering::Relaxed) {
            self.mark_gap();
            self.request_keyframe.store(true, Ordering::Relaxed);
        }
    }

    fn frame_lost(&self) {
        self.stream_lost(self.gop_epoch.load(Ordering::Relaxed));
    }

    fn take_next(&self) -> Option<PendingVideoFrame> {
        self.lock_slot().queue.pop_front()
    }

    fn release_slot(&self) {
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
        self.capacity_freed.notify_one();
    }

    /// Waits until a new stream may be opened; `false` once the connection
    /// closed.
    async fn wait_for_capacity(&self, connection: &Connection) -> bool {
        let cap = if self.gop_video.load(Ordering::Acquire) {
            MAX_IN_FLIGHT_SEGMENTS
        } else {
            MAX_IN_FLIGHT_FRAMES
        };
        while self.in_flight.load(Ordering::Acquire) >= cap {
            tokio::select! {
                _ = self.capacity_freed.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                _ = connection.closed() => return false,
            }
        }
        true
    }

    /// Finishes a GOP segment and confirms its delivery in the background.
    fn retire(&self, mut segment: GopSegment, peer_id: &str) {
        let writer = self.clone();
        let peer_id = peer_id.to_string();
        tokio::spawn(async move {
            let deadline = if segment.has_keyframe {
                KEYFRAME_DELIVERY_DEADLINE
            } else {
                DELTA_DELIVERY_DEADLINE
            };
            if let Err(reason) = finish_and_confirm(&mut segment.stream, deadline).await {
                tracing::debug!("Video segment to {peer_id} not delivered: {reason}");
                writer.stream_lost(segment.epoch);
            }
            writer.release_slot();
        });
    }

    pub fn spawn(self, peer_id: String, connection: Connection) {
        tokio::spawn(async move {
            let mut seq: u32 = 0;
            let mut segment: Option<GopSegment> = None;
            loop {
                let roll_at = segment
                    .as_ref()
                    .map(|s| tokio::time::Instant::from_std(s.opened + GOP_SEGMENT_MAX_AGE));
                tokio::select! {
                    _ = self.notify.notified() => {}
                    _ = async {
                        match roll_at {
                            Some(at) => tokio::time::sleep_until(at).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        // Idle segment (no frames for a while): close it so
                        // its delivery is confirmed now.
                        if let Some(segment) = segment.take() {
                            self.retire(segment, &peer_id);
                        }
                        continue;
                    }
                    _ = connection.closed() => break,
                }
                while let Some(frame) = self.take_next() {
                    if segment
                        .as_ref()
                        .is_some_and(|s| frame.is_keyframe || s.opened.elapsed() >= GOP_SEGMENT_MAX_AGE)
                    {
                        if let Some(segment) = segment.take() {
                            self.retire(segment, &peer_id);
                        }
                    }
                    if segment.is_none() && !self.wait_for_capacity(&connection).await {
                        return;
                    }
                    if !frame.is_keyframe && frame.queued_at.elapsed() > MAX_QUEUED_FRAME_AGE {
                        self.frame_lost();
                        continue;
                    }
                    if frame.is_keyframe {
                        self.gop_epoch.fetch_add(1, Ordering::Relaxed);
                    }
                    let epoch = self.gop_epoch.load(Ordering::Relaxed);
                    seq = seq.wrapping_add(1);

                    if segment.is_none() && self.gop_video.load(Ordering::Acquire) {
                        match open_gop_segment(&connection, frame.is_keyframe, epoch).await {
                            Ok(opened) => {
                                self.in_flight.fetch_add(1, Ordering::AcqRel);
                                segment = Some(opened);
                            }
                            Err(reason) => {
                                tracing::debug!("Video stream to {peer_id} not opened: {reason}");
                                self.frame_lost();
                                continue;
                            }
                        }
                    }
                    if let Some(current) = segment.as_mut() {
                        if let Err(reason) = write_gop_frame(&mut current.stream, seq, &frame).await {
                            tracing::debug!("Video frame {seq} to {peer_id} not delivered: {reason}");
                            let _ = current.stream.reset(0u32.into());
                            segment = None;
                            self.release_slot();
                            self.frame_lost();
                        }
                        continue;
                    }

                    self.in_flight.fetch_add(1, Ordering::AcqRel);
                    let writer = self.clone();
                    let connection = connection.clone();
                    let peer_id = peer_id.clone();
                    tokio::spawn(async move {
                        if let Err(reason) = send_frame(&connection, seq, &frame).await {
                            tracing::debug!("Video frame {seq} to {peer_id} not delivered: {reason}");
                            writer.stream_lost(epoch);
                        }
                        writer.release_slot();
                    });
                }
            }
            tracing::info!("Video writer closed for peer {peer_id}");
        });
    }
}

async fn open_uni(connection: &Connection) -> Result<SendStream, String> {
    tokio::time::timeout(STREAM_OPEN_TIMEOUT, connection.open_uni())
        .await
        .map_err(|_| "timed out opening stream".to_string())?
        .map_err(|e| e.to_string())
}

async fn open_gop_segment(connection: &Connection, keyframe: bool, epoch: u32) -> Result<GopSegment, String> {
    let mut stream = open_uni(connection).await?;
    let _ = stream.set_priority(if keyframe { 50 } else { 30 });
    stream
        .write_all(&[STREAM_VIDEO_GOP])
        .await
        .map_err(|e| e.to_string())?;
    Ok(GopSegment {
        stream,
        opened: Instant::now(),
        epoch,
        has_keyframe: keyframe,
    })
}

async fn write_gop_frame(stream: &mut SendStream, seq: u32, frame: &PendingVideoFrame) -> Result<(), String> {
    let mut chunks = gop_frame_chunks(seq, frame);
    match tokio::time::timeout(frame.deadline(), stream.write_all_chunks(&mut chunks)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("write deadline exceeded".into()),
    }
}

/// Finishes `stream` and waits for the peer to acknowledge all of it,
/// resetting it once `deadline` passes.
async fn finish_and_confirm(stream: &mut SendStream, deadline: Duration) -> Result<(), String> {
    stream.finish().map_err(|e| e.to_string())?;
    match tokio::time::timeout(deadline, stream.stopped()).await {
        Ok(Ok(None)) => Ok(()),
        Ok(Ok(Some(code))) => Err(format!("stopped by peer ({code})")),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => {
            let _ = stream.reset(0u32.into());
            Err("delivery deadline exceeded".into())
        }
    }
}

/// One frame on its own `STREAM_VIDEO` stream (0.14.x peers).
async fn send_frame(connection: &Connection, seq: u32, frame: &PendingVideoFrame) -> Result<(), String> {
    let deadline = frame.deadline();
    let started = Instant::now();
    let mut stream = open_uni(connection).await?;
    let _ = stream.set_priority(if frame.is_keyframe { 50 } else { 30 });
    let mut chunks = legacy_frame_chunks(seq, frame);
    match tokio::time::timeout(deadline, stream.write_all_chunks(&mut chunks)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e.to_string()),
        Err(_) => {
            let _ = stream.reset(0u32.into());
            return Err("write deadline exceeded".into());
        }
    }
    finish_and_confirm(&mut stream, deadline.saturating_sub(started.elapsed())).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seq: u32, key: bool) -> ReceivedVideoFrame {
        ReceivedVideoFrame {
            seq,
            timestamp_ms: seq as u64 * 83,
            is_keyframe: key,
            payload: vec![seq as u8],
        }
    }

    fn seqs(out: &ReorderOutput) -> Vec<u32> {
        out.ready.iter().map(|f| f.seq).collect()
    }

    fn outgoing(timestamp_ms: u64, payload: &[u8]) -> PendingVideoFrame {
        PendingVideoFrame {
            timestamp_ms,
            payload: Bytes::copy_from_slice(payload),
            is_keyframe: crate::codec::is_keyframe(payload),
            queued_at: Instant::now(),
        }
    }

    fn concat(chunks: [Bytes; 2]) -> Vec<u8> {
        chunks.concat()
    }

    #[test]
    fn legacy_header_round_trips() {
        let frame = outgoing(1234, &[1, 2, 3]);
        let chunks = legacy_frame_chunks(7, &frame);
        assert_eq!(chunks[1].as_ptr(), frame.payload.as_ptr(), "payload is not copied");
        let bytes = concat(chunks);
        assert_eq!(bytes[0], STREAM_VIDEO);
        let (seq, ts, payload) = decode_video_frame(&bytes[1..]).unwrap();
        assert_eq!((seq, ts, payload), (7, 1234, &[1u8, 2, 3][..]));
        assert!(decode_video_frame(&bytes[1..13]).is_none());
    }

    const KEY: &[u8] = &[0, 0, 0, 1, 0x65, 0xaa];
    const DELTA: &[u8] = &[0, 0, 0, 1, 0x41, 0xbb, 0xcc];

    /// The bytes a GOP stream carries for `frames` (seq, payload).
    fn gop_stream(frames: &[(u32, &[u8])]) -> Vec<u8> {
        let mut stream = vec![STREAM_VIDEO_GOP];
        for (seq, payload) in frames {
            let frame = outgoing(*seq as u64 * 42, payload);
            let chunks = gop_frame_chunks(*seq, &frame);
            assert_eq!(chunks[1].as_ptr(), frame.payload.as_ptr(), "payload is not copied");
            stream.extend(concat(chunks));
        }
        stream
    }

    async fn read_all(stream: &[u8]) -> (Vec<ReceivedVideoFrame>, io::Result<()>) {
        assert_eq!(stream[0], STREAM_VIDEO_GOP);
        let mut recv = &stream[1..];
        let mut frames = Vec::new();
        loop {
            match read_gop_frame(&mut recv).await {
                Ok(Some(body)) => {
                    let (seq, timestamp_ms, payload) = decode_video_frame(&body).unwrap();
                    frames.push(ReceivedVideoFrame {
                        seq,
                        timestamp_ms,
                        is_keyframe: crate::codec::is_keyframe(payload),
                        payload: payload.to_vec(),
                    });
                }
                Ok(None) => return (frames, Ok(())),
                Err(e) => return (frames, Err(e)),
            }
        }
    }

    #[tokio::test]
    async fn gop_stream_carries_a_whole_gop_in_order() {
        let stream = gop_stream(&[(1, KEY), (2, DELTA), (3, DELTA)]);
        // frame_len counts seq + timestamp + payload.
        assert_eq!(u32::from_be_bytes(stream[1..5].try_into().unwrap()), 12 + KEY.len() as u32);
        let (frames, end) = read_all(&stream).await;
        end.unwrap();
        let got: Vec<_> = frames.iter().map(|f| (f.seq, f.timestamp_ms, f.is_keyframe, f.payload.as_slice())).collect();
        assert_eq!(got, vec![(1, 42, true, KEY), (2, 84, false, DELTA), (3, 126, false, DELTA)]);
    }

    #[tokio::test]
    async fn gop_stream_rejects_bad_lengths_and_truncation() {
        let mut huge = vec![STREAM_VIDEO_GOP];
        huge.extend(((VIDEO_FRAME_HEADER_LEN + MAX_VIDEO_FRAME_BYTES + 1) as u32).to_be_bytes());
        assert!(read_all(&huge).await.1.is_err());
        let mut empty = vec![STREAM_VIDEO_GOP];
        empty.extend((VIDEO_FRAME_HEADER_LEN as u32).to_be_bytes());
        empty.extend([0u8; VIDEO_FRAME_HEADER_LEN]);
        assert!(read_all(&empty).await.1.is_err());
        // Cut mid-frame (the sender reset it): earlier frames still count.
        let stream = gop_stream(&[(1, KEY), (2, DELTA)]);
        let (frames, end) = read_all(&stream[..stream.len() - 2]).await;
        assert_eq!(frames.len(), 1);
        assert!(end.is_err());
    }

    #[tokio::test]
    async fn mid_gop_reset_recovers_at_the_next_gop() {
        let now = Instant::now();
        let mut buf = VideoReorderBuffer::new();
        // GOP A is reset after frame 2 (frame 3 never arrives).
        let a = gop_stream(&[(1, KEY), (2, DELTA), (3, DELTA)]);
        let cut = a.len() - DELTA.len() - 4;
        let (frames_a, end) = read_all(&a[..cut]).await;
        assert!(end.is_err());
        // GOP B starts at the next keyframe on a fresh stream.
        let (frames_b, end) = read_all(&gop_stream(&[(4, KEY), (5, DELTA)])).await;
        end.unwrap();
        let mut ready = Vec::new();
        for frame in frames_a.into_iter().chain(frames_b) {
            ready.extend(buf.push(frame, now).ready.into_iter().map(|f| f.seq));
        }
        assert_eq!(ready, vec![1, 2, 4, 5]);
    }

    #[test]
    fn deltas_before_first_keyframe_are_withheld() {
        let mut buf = VideoReorderBuffer::new();
        let now = Instant::now();
        let out = buf.push(frame(1, false), now);
        assert!(out.ready.is_empty());
        assert!(out.need_keyframe);
        let out = buf.push(frame(2, true), now);
        assert_eq!(seqs(&out), vec![2]);
        assert!(!out.need_keyframe);
    }

    #[test]
    fn reordered_frames_are_released_in_order() {
        let mut buf = VideoReorderBuffer::new();
        let now = Instant::now();
        buf.push(frame(1, true), now);
        assert!(buf.push(frame(3, false), now).ready.is_empty());
        let out = buf.push(frame(2, false), now);
        assert_eq!(seqs(&out), vec![2, 3]);
    }

    #[test]
    fn delta_arriving_before_its_keyframe_is_kept() {
        let mut buf = VideoReorderBuffer::new();
        let now = Instant::now();
        buf.push(frame(1, true), now);
        buf.push(frame(2, false), now);
        // Big keyframe 3 finishes after delta 4.
        assert!(buf.push(frame(4, false), now).ready.is_empty());
        let out = buf.push(frame(3, true), now);
        assert_eq!(seqs(&out), vec![3, 4]);
    }

    #[test]
    fn permanent_hole_drops_dependents_and_requests_keyframe() {
        let mut buf = VideoReorderBuffer::new();
        let start = Instant::now();
        buf.push(frame(1, true), start);
        buf.push(frame(3, false), start);
        let out = buf.push(frame(4, false), start + REORDER_GAP_TIMEOUT);
        assert!(out.ready.is_empty());
        assert!(out.need_keyframe);
        // Late arrival of the missing frame no longer resurrects the chain.
        let out = buf.push(frame(2, false), start + REORDER_GAP_TIMEOUT);
        assert!(out.ready.is_empty());
        let out = buf.push(frame(5, true), start + REORDER_GAP_TIMEOUT);
        assert_eq!(seqs(&out), vec![5]);
    }

    #[test]
    fn overflowing_the_hold_while_chained_resets_and_requests_keyframe() {
        let mut buf = VideoReorderBuffer::new();
        let now = Instant::now();
        buf.push(frame(1, true), now);
        // Frame 2 is missing; 3.. pile up before the gap timeout.
        for seq in 3..(3 + REORDER_MAX_HELD as u32) {
            let out = buf.push(frame(seq, false), now);
            assert!(out.ready.is_empty());
            assert!(!out.need_keyframe, "held {seq} within the cap");
        }
        let out = buf.push(frame(3 + REORDER_MAX_HELD as u32, false), now);
        assert!(out.ready.is_empty());
        assert!(
            out.need_keyframe,
            "overflow must reset and ask for a keyframe"
        );
        // The chain restarts only at a keyframe.
        assert!(buf.push(frame(2, false), now).ready.is_empty());
        let key = 4 + REORDER_MAX_HELD as u32;
        assert_eq!(seqs(&buf.push(frame(key, true), now)), vec![key]);
    }

    #[test]
    fn keyframe_after_hole_resyncs_immediately() {
        let mut buf = VideoReorderBuffer::new();
        let now = Instant::now();
        buf.push(frame(1, true), now);
        buf.push(frame(3, false), now);
        let out = buf.push(frame(4, true), now);
        assert_eq!(seqs(&out), vec![4]);
        assert!(buf.push(frame(3, false), now).ready.is_empty());
    }

    #[test]
    fn duplicates_and_late_frames_are_ignored() {
        let mut buf = VideoReorderBuffer::new();
        let now = Instant::now();
        buf.push(frame(1, true), now);
        buf.push(frame(2, false), now);
        assert!(buf.push(frame(2, false), now).ready.is_empty());
        assert!(buf.push(frame(1, true), now).ready.is_empty());
    }

    fn pending(key: bool) -> PendingVideoFrame {
        PendingVideoFrame {
            timestamp_ms: 0,
            payload: Bytes::from_static(&[0]),
            is_keyframe: key,
            queued_at: Instant::now(),
        }
    }

    fn queued(writer: &PeerVideoWriter) -> usize {
        writer.lock_slot().queue.len()
    }

    #[test]
    fn writer_waits_for_keyframe_on_a_new_connection() {
        let request = Arc::new(AtomicBool::new(false));
        let writer = PeerVideoWriter::new(request.clone());
        writer.enqueue(pending(false));
        assert_eq!(queued(&writer), 0);
        assert!(request.load(Ordering::Relaxed));
        writer.enqueue(pending(true));
        assert_eq!(queued(&writer), 1);
    }

    #[test]
    fn a_short_burst_is_absorbed_without_breaking_the_chain() {
        let request = Arc::new(AtomicBool::new(false));
        let writer = PeerVideoWriter::new(request.clone());
        writer.enqueue(pending(true));
        request.store(false, Ordering::Relaxed);
        // Writer stalled for two frame intervals: both deltas wait their turn.
        writer.enqueue(pending(false));
        writer.enqueue(pending(false));
        assert_eq!(queued(&writer), WRITER_QUEUE_LEN);
        assert!(!writer.lock_slot().awaiting_keyframe);
        assert!(!request.load(Ordering::Relaxed));
        assert_eq!(writer.take_dropped_frames(), 0);
    }

    #[test]
    fn overflowing_the_queue_breaks_the_chain_until_the_next_keyframe() {
        let request = Arc::new(AtomicBool::new(false));
        let writer = PeerVideoWriter::new(request.clone());
        writer.enqueue(pending(true));
        writer.take_next();
        for _ in 0..WRITER_QUEUE_LEN {
            writer.enqueue(pending(false));
        }
        request.store(false, Ordering::Relaxed);
        // Fourth delta in a row with the writer stuck: the stale queue goes.
        writer.enqueue(pending(false));
        assert_eq!(queued(&writer), 0);
        assert!(writer.lock_slot().awaiting_keyframe);
        assert!(request.load(Ordering::Relaxed));
        assert_eq!(writer.take_dropped_frames(), WRITER_QUEUE_LEN as u32 + 1);
        // Every delta after it is skipped until a keyframe.
        writer.enqueue(pending(false));
        assert_eq!(queued(&writer), 0);
        writer.enqueue(pending(true));
        assert!(!writer.lock_slot().awaiting_keyframe);
        assert_eq!(queued(&writer), 1);
    }

    #[test]
    fn overflow_keeps_a_queued_keyframe() {
        let writer = PeerVideoWriter::new(Arc::new(AtomicBool::new(false)));
        writer.enqueue(pending(true));
        for _ in 0..WRITER_QUEUE_LEN {
            writer.enqueue(pending(false));
        }
        assert_eq!(queued(&writer), 1);
        assert!(writer.take_next().is_some_and(|f| f.is_keyframe));
    }

    #[test]
    fn losing_an_older_gop_does_not_break_the_current_chain() {
        let request = Arc::new(AtomicBool::new(false));
        let writer = PeerVideoWriter::new(request.clone());
        writer.enqueue(pending(true));
        writer.take_next();
        let old_epoch = writer.gop_epoch.fetch_add(1, Ordering::Relaxed);
        writer.stream_lost(old_epoch);
        assert!(!writer.lock_slot().awaiting_keyframe);
        assert!(!request.load(Ordering::Relaxed));
        assert_eq!(writer.take_dropped_frames(), 1, "still a congestion signal");
        writer.frame_lost();
        assert!(writer.lock_slot().awaiting_keyframe);
        assert!(request.load(Ordering::Relaxed));
    }

    #[test]
    fn mark_gap_discards_queued_deltas() {
        let writer = PeerVideoWriter::new(Arc::new(AtomicBool::new(false)));
        writer.enqueue(pending(true));
        writer.take_next();
        writer.enqueue(pending(false));
        writer.mark_gap();
        assert_eq!(queued(&writer), 0);
        assert!(writer.lock_slot().awaiting_keyframe);
    }
}
