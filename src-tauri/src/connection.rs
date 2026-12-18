use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use bytes::Bytes;
use iroh::endpoint::{Connection, ConnectionError, PathId, RecvStream, SendStream};
use tokio::sync::{broadcast, Mutex, Notify, Semaphore};

use crate::call_auth;
use crate::codec::is_keyframe;
use crate::events::EventBus;
use crate::messages::{
    AudioDatagram, AudioPacket, ControlAction, DmMessage, Event, PeerConnectionKind,
    VideoLayerRequest, VideoPacket, MAX_CHAT_FRAME_BYTES, MAX_CONTROL_FRAME_BYTES,
    MAX_DM_FRAME_BYTES, STREAM_CHAT, STREAM_CONTROL, STREAM_DM, STREAM_VIDEO, STREAM_VIDEO_GOP,
};
use crate::quality::{self, KeyframeGate, LayerDemand, VideoLayer};
use crate::storage::Storage;
use crate::video_transport::{
    decode_video_frame, read_gop_frame, PeerVideoWriter, PendingVideoFrame, ReceivedVideoFrame,
    VideoReorderBuffer, MAX_VIDEO_FRAME_BYTES, VIDEO_FRAME_HEADER_LEN, VIDEO_FRAME_READ_TIMEOUT,
};

mod dm;

use dm::*;
pub use dm::PeerTrust;
pub(crate) use dm::{voice_extension_for_mime, voice_mime_for_extension};

const CALL_DIAL_TIMEOUT: Duration = Duration::from_secs(20);
const MESH_DIAL_TIMEOUT: Duration = Duration::from_secs(15);
const STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(8);
const CONTROL_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const CHAT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const SUSPECT_AFTER_MS: u64 = 10_000;
const RECONNECT_AFTER_MS: u64 = 35_000;
const DISCONNECT_AFTER_MS: u64 = 120_000;
const RECONNECT_RETRY_AFTER_MS: u64 = 15_000;
/// A `Reconnecting` peer whose connection is already closed is retried after
/// this short backoff instead of waiting out `RECONNECT_AFTER_MS` of silence.
const CLOSED_RECONNECT_RETRY_AFTER_MS: u64 = 5_000;
/// How long a new call connection may take to present a valid `CallAuth`.
const CALL_AUTH_TIMEOUT: Duration = Duration::from_secs(5);
/// Bound on reading the 1-byte stream type of a freshly accepted stream, so a
/// peer opening streams and never writing can't park a task forever.
const STREAM_TYPE_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Concurrent mesh auto-dials triggered by `PeerAnnounce`.
const MAX_CONCURRENT_MESH_DIALS: usize = 4;
/// Inbound `KeyframeRequest`s honored per peer at most this often.
const KEYFRAME_REQUEST_MIN_INTERVAL_MS: u64 = 500;
/// One extra attempt for the initial call/DM dial, after a short pause. Covers
/// a peer whose relay path is still settling without turning a genuine
/// failure into a long retry loop. Mesh auto-connect and the liveness-driven
/// reconnect ladder already have their own retry cadence and are untouched.
const INITIAL_DIAL_RETRY_BACKOFF: Duration = Duration::from_millis(500);

// Close reasons on call connections. The peer sees them in its close watcher,
// which decides via `classify_call_close` whether the peer is gone for good.
/// The user hung up (`end_call`).
const CLOSE_CALL_ENDED: &[u8] = b"call ended";
/// The liveness ladder gave up on the peer.
const CLOSE_PEER_TIMEOUT: &[u8] = b"peer timeout";
/// No call session is active on our side (ghost-call gate).
const CLOSE_CALL_NOT_ACTIVE: &[u8] = b"call_not_active";
/// A redial finished after the peer stopped being wanted.
const CLOSE_RECONNECT_NO_LONGER_WANTED: &[u8] = b"reconnect_no_longer_wanted";
/// Crossed dial / arbitration: the other connection to this peer wins.
const CLOSE_DUPLICATE_CALL_CONNECTION: &[u8] = b"duplicate_call_connection";
/// A newer connection to the same peer took this one's place.
const CLOSE_REPLACED_CALL_CONNECTION: &[u8] = b"replaced_call_connection";
/// Evicted: already closed on our side when a new candidate arrived.
const CLOSE_STALE_CALL_CONNECTION: &[u8] = b"stale_call_connection";
/// Evicted: presence saw the peer rejoin after this connection was made.
const CLOSE_PEER_REJOINED_GOSSIP: &[u8] = b"peer_rejoined_gossip";
/// Evicted: the initiator re-dialed in the same direction.
const CLOSE_SUPERSEDED_BY_REDIAL: &[u8] = b"superseded_by_redial";
/// A control write timed out and the stream was reset; it can't be reopened
/// on this connection, so both sides redial.
const CLOSE_CONTROL_STREAM_STALLED: &[u8] = b"control_stream_stalled";
/// Same as `CLOSE_CONTROL_STREAM_STALLED`, for the chat stream.
const CLOSE_CHAT_STREAM_STALLED: &[u8] = b"chat_stream_stalled";
/// The peer didn't prove possession of the call's room secret in time.
pub(crate) const CLOSE_CALL_AUTH_REJECTED: &[u8] = b"call_auth_rejected";

/// What a call connection's close means for the peer entry and its ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallCloseDisposition {
    /// The path broke but both sides still want the call: redial now.
    Reconnect,
    /// The connection went away (replaced, deduplicated, reset, …) but
    /// nobody hung up: drop the entry, keep the ticket for a later redial.
    KeepTicket,
    /// A deliberate hang-up/teardown: drop the entry and forget the ticket
    /// so it isn't re-announced to the peers of a future call.
    ForgetTicket,
}

/// The single place deciding what each call close reason means. Only real
/// hang-ups forget the ticket: replacement and arbitration closes routinely
/// reach a peer that is still in the call (e.g. our entry still points at
/// the connection the peer just replaced), and wiping its ticket there
/// would make it impossible to redial it later.
fn classify_call_close(error: &ConnectionError) -> CallCloseDisposition {
    match error {
        // Silent drop: the network went away, not the peer.
        ConnectionError::TimedOut => CallCloseDisposition::Reconnect,
        // We closed it ourselves. Every deliberate local teardown removes
        // (or replaces) the entry first, so the watcher's connection-scoped
        // handling is a no-op for them; an entry still on this connection
        // means we closed a broken path while staying in the call.
        ConnectionError::LocallyClosed => CallCloseDisposition::Reconnect,
        ConnectionError::ApplicationClosed(close) => classify_call_close_reason(&close.reason),
        _ => CallCloseDisposition::KeepTicket,
    }
}

fn classify_call_close_reason(reason: &[u8]) -> CallCloseDisposition {
    match reason {
        // Empty: the peer's endpoint shut down (app quit).
        CLOSE_CALL_ENDED
        | CLOSE_PEER_TIMEOUT
        | CLOSE_CALL_NOT_ACTIVE
        | CLOSE_CALL_AUTH_REJECTED
        | CLOSE_RECONNECT_NO_LONGER_WANTED
        | b"" => CallCloseDisposition::ForgetTicket,
        CLOSE_DUPLICATE_CALL_CONNECTION
        | CLOSE_REPLACED_CALL_CONNECTION
        | CLOSE_STALE_CALL_CONNECTION
        | CLOSE_PEER_REJOINED_GOSSIP
        | CLOSE_SUPERSEDED_BY_REDIAL => CallCloseDisposition::KeepTicket,
        CLOSE_CONTROL_STREAM_STALLED | CLOSE_CHAT_STREAM_STALLED => CallCloseDisposition::Reconnect,
        // Unknown (e.g. a newer peer's reason): not known to be a hang-up.
        _ => CallCloseDisposition::KeepTicket,
    }
}

/// The canonical string form of a node id — the one `remote_id().to_string()`
/// produces, and the key of every per-peer map here — or `None` if `id` isn't
/// a valid node id. Accepts any encoding `iroh::PublicKey` parses (e.g. a
/// base32 id typed in by a user).
pub fn canonical_node_id(id: &str) -> Option<String> {
    // Hex parsing is lowercase-only; base32 is case-insensitive.
    id.trim()
        .to_ascii_lowercase()
        .parse::<iroh::PublicKey>()
        .ok()
        .map(|key| key.to_string())
}

async fn with_timeout<T, F>(
    timeout_duration: Duration,
    timeout_message: impl Into<String>,
    future: F,
) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let timeout_message = timeout_message.into();
    tokio::time::timeout(timeout_duration, future)
        .await
        .map_err(|_| anyhow::anyhow!(timeout_message))?
}

async fn dial_peer_with_timeout(
    endpoint: &iroh::Endpoint,
    addr: iroh::EndpointAddr,
    alpn: &'static [u8],
    timeout_duration: Duration,
    timeout_message: &'static str,
) -> Result<Connection> {
    with_timeout(timeout_duration, timeout_message, async {
        Ok(endpoint.connect(addr, alpn).await?)
    })
    .await
}

async fn open_typed_bi_stream(
    connection: &Connection,
    stream_type: u8,
    stream_name: &'static str,
) -> Result<(SendStream, RecvStream)> {
    with_timeout(
        STREAM_OPEN_TIMEOUT,
        format!("timed out opening {stream_name} stream"),
        async {
            let (mut send, recv) = connection.open_bi().await?;
            send.write_all(&[stream_type]).await?;
            Ok((send, recv))
        },
    )
    .await
}

/// Writes one length-prefixed frame to a shared send stream, bounding both
/// the wait for the stream lock and the write itself by `timeout`.
///
/// A write that times out may have put part of the frame on the wire; any
/// later frame would then be parsed from the middle of this one. So on a
/// write timeout the stream is taken out of its slot and reset: later writes
/// fail loudly ("unavailable"), and the caller gets `FrameWriteError::Stalled`
/// so it can tear down the path the stream belonged to (see `send_control`,
/// `write_dm_frame`) instead of silently corrupting the framing.
async fn write_frame_or_reset(
    slot: &Mutex<Option<SendStream>>,
    data: &[u8],
    timeout: Duration,
    stream_name: &str,
) -> std::result::Result<(), FrameWriteError> {
    write_frame_or_reset_tracked(slot, None, data, timeout, stream_name).await
}

/// `write_frame_or_reset` that also clears `attached` when it takes the
/// stream out of its slot, so probes can read the flag without locking the
/// slot (which a writer may hold for the whole write timeout).
async fn write_frame_or_reset_tracked(
    slot: &Mutex<Option<SendStream>>,
    attached: Option<&AtomicBool>,
    data: &[u8],
    timeout: Duration,
    stream_name: &str,
) -> std::result::Result<(), FrameWriteError> {
    let mut guard = tokio::time::timeout(timeout, slot.lock())
        .await
        .map_err(|_| FrameWriteError::LockTimeout(stream_name.to_string()))?;
    let Some(send) = guard.as_mut() else {
        return Err(FrameWriteError::Unavailable(stream_name.to_string()));
    };
    match tokio::time::timeout(timeout, crate::messages::write_framed(send, data)).await {
        Ok(result) => result.map_err(FrameWriteError::Io),
        Err(_) => {
            if let Some(mut send) = guard.take() {
                let _ = send.reset(0u32.into());
            }
            if let Some(attached) = attached {
                attached.store(false, Ordering::Release);
            }
            Err(FrameWriteError::Stalled(stream_name.to_string()))
        }
    }
}

#[derive(Debug)]
enum FrameWriteError {
    /// Another writer held the stream for the whole timeout.
    LockTimeout(String),
    /// The stream was already taken out of its slot.
    Unavailable(String),
    /// The write itself did not complete in time; the stream was reset and
    /// can't be used again. The caller must retire the path it belonged to.
    Stalled(String),
    Io(iroh::endpoint::WriteError),
}

impl FrameWriteError {
    fn is_stalled(&self) -> bool {
        matches!(self, Self::Stalled(_))
    }
}

impl std::fmt::Display for FrameWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LockTimeout(name) => write!(f, "timed out waiting for {name} stream"),
            Self::Unavailable(name) => write!(f, "{name} stream is unavailable"),
            Self::Stalled(name) => write!(f, "timed out writing {name} frame; stream reset"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FrameWriteError {}

/// The peer-facing bidi streams of a call connection that we write frames to.
#[derive(Debug, Clone, Copy)]
enum CallStream {
    Chat,
    Control,
}

impl CallStream {
    fn name(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Control => "control",
        }
    }

    fn write_timeout(self) -> Duration {
        match self {
            Self::Chat => CHAT_WRITE_TIMEOUT,
            Self::Control => CONTROL_WRITE_TIMEOUT,
        }
    }

    fn stall_close_reason(self) -> &'static [u8] {
        match self {
            Self::Chat => CLOSE_CHAT_STREAM_STALLED,
            Self::Control => CLOSE_CONTROL_STREAM_STALLED,
        }
    }
}

/// Writes one frame to a call connection's chat or control stream.
///
/// A stalled write resets the stream, and it can't be replaced on this
/// connection: the peer accepts one bidi stream per type for the connection's
/// lifetime, and inbound media alone keeps liveness from ever noticing. So a
/// stall closes the whole connection with a reconnect reason
/// (`classify_call_close`): our close watcher sees it closed under a live
/// entry and the peer sees the reason, and both start the normal redial.
async fn write_call_frame(
    peer_id: &str,
    slot: &Mutex<Option<SendStream>>,
    connection: &Connection,
    data: &[u8],
    stream: CallStream,
) -> std::result::Result<(), FrameWriteError> {
    let result = write_frame_or_reset(slot, data, stream.write_timeout(), stream.name()).await;
    if result.as_ref().is_err_and(FrameWriteError::is_stalled) {
        tracing::warn!(
            "{} stream to {peer_id} stalled; closing the call connection to reconnect",
            stream.name()
        );
        connection.close(0u32.into(), stream.stall_close_reason());
    }
    result
}

fn relay_targets_for_announce<'a>(
    peer_ids: impl IntoIterator<Item = &'a String>,
    sender_id: &str,
    announced_peer_id: &str,
) -> Vec<String> {
    peer_ids
        .into_iter()
        .filter(|id| id.as_str() != sender_id && id.as_str() != announced_peer_id)
        .cloned()
        .collect()
}

/// Record inbound traffic on a call connection for the liveness ladder.
fn mark_active(last_activity_ms: &AtomicU64) {
    last_activity_ms.store(ConnectionManager::current_timestamp_ms(), Ordering::Relaxed);
}

/// Whether a peer-opened bidi stream of `stream_type` may be accepted on a
/// call connection: one each of chat, control and DM; records it as seen.
fn accept_call_bi_stream_type(seen: &mut HashSet<u8>, stream_type: u8) -> bool {
    matches!(stream_type, STREAM_CHAT | STREAM_CONTROL | STREAM_DM) && seen.insert(stream_type)
}

/// Tickets to announce to a newly connected call peer: every cached ticket of
/// another peer that is currently connected to us.
fn tickets_to_announce(
    tickets: &HashMap<String, PeerTicketRecord>,
    current_peer_ids: &HashSet<String>,
    new_peer_id: &str,
) -> Vec<(String, String)> {
    tickets
        .iter()
        .filter(|(id, _)| id.as_str() != new_peer_id && current_peer_ids.contains(id.as_str()))
        .map(|(id, record)| (id.clone(), record.ticket.clone()))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectionDirection {
    Inbound,
    Outbound,
}

fn preferred_connection_direction(
    local_node_id: &str,
    remote_peer_id: &str,
) -> ConnectionDirection {
    if local_node_id > remote_peer_id {
        ConnectionDirection::Outbound
    } else {
        ConnectionDirection::Inbound
    }
}

fn should_replace_connection(
    local_node_id: &str,
    remote_peer_id: &str,
    existing_direction: ConnectionDirection,
    candidate_direction: ConnectionDirection,
) -> bool {
    existing_direction != candidate_direction
        && candidate_direction == preferred_connection_direction(local_node_id, remote_peer_id)
}

fn should_accept_call_connection_candidate(
    local_node_id: Option<&str>,
    remote_peer_id: &str,
    existing_direction: ConnectionDirection,
    existing_status: &PeerConnectionKind,
    candidate_direction: ConnectionDirection,
) -> bool {
    if existing_status == &PeerConnectionKind::Reconnecting {
        return true;
    }

    local_node_id.is_some_and(|local_id| {
        should_replace_connection(
            local_id,
            remote_peer_id,
            existing_direction,
            candidate_direction,
        )
    })
}

struct PeerConnection {
    connection: Connection,
    direction: ConnectionDirection,
    chat_send: Arc<Mutex<Option<SendStream>>>,
    control_send: Arc<Mutex<Option<SendStream>>>,
    video_writer: PeerVideoWriter,
    /// Requested video layer: 0=High, 1=Low, 2=None
    requested_video_layer: Arc<AtomicU8>,
    /// This peer's own congestion level (`quality::SendQualityController`).
    congestion_level: AtomicU8,
    /// Layer it actually receives (`quality::effective_layer`), same codes.
    effective_layer: AtomicU8,
    /// It needs a keyframe of its layer (lost frame, new connection, layer
    /// switch); folded into the global `KeyframeGate`.
    pending_keyframe: Arc<AtomicBool>,
    last_activity_ms: Arc<AtomicU64>,
    connection_status: PeerConnectionKind,
    /// When this call entry was established. Used to detect entries that
    /// pre-date a remote restart (gossip NeighborUp newer than this).
    established_at: std::time::Instant,
    /// When we last honored a `KeyframeRequest` from this peer (rate limit).
    last_keyframe_request_ms: Arc<AtomicU64>,
    /// When the liveness ladder last started a redial for this entry.
    reconnect_attempted_ms: Arc<AtomicU64>,
    /// Outbound audio datagram sequence counter. Lives on the peer entry so
    /// the audio hot path never needs a separate map lock.
    audio_sequence: Arc<AtomicU16>,
}

impl PeerConnection {
    /// Liveness hasn't flagged it as silent (Suspect/Reconnecting).
    fn is_reachable(&self) -> bool {
        matches!(
            self.connection_status,
            PeerConnectionKind::Connected | PeerConnectionKind::Connecting
        )
    }

    fn layer(&self) -> Option<VideoLayer> {
        quality::layer_from_code(self.effective_layer.load(Ordering::Relaxed))
    }

    /// Recomputes the effective layer; on a change the next frame it gets
    /// must be an IDR of the new layer.
    fn refresh_layer(&self) -> Option<VideoLayer> {
        let layer = quality::effective_layer(
            self.requested_video_layer.load(Ordering::Relaxed),
            self.congestion_level.load(Ordering::Relaxed),
        );
        let code = quality::layer_code(layer);
        if self.effective_layer.swap(code, Ordering::Relaxed) != code {
            self.video_writer.mark_gap();
            self.pending_keyframe.store(layer.is_some(), Ordering::Relaxed);
        }
        layer
    }
}

struct ConnectingReservation {
    reservations: Arc<StdMutex<HashSet<String>>>,
    peer_id: String,
    active: bool,
    /// Woken when the reservation releases, so waiters polling "is a connect
    /// still in progress?" can block on a Notify instead of busy-sleeping.
    release_notify: Option<Arc<Notify>>,
}

impl ConnectingReservation {
    fn try_reserve(
        reservations: Arc<StdMutex<HashSet<String>>>,
        peer_id: &str,
        release_notify: Option<Arc<Notify>>,
    ) -> Option<Self> {
        let inserted = {
            let mut guard = reservations
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            guard.insert(peer_id.to_string())
        };

        inserted.then(|| Self {
            reservations,
            peer_id: peer_id.to_string(),
            active: true,
            release_notify,
        })
    }
}

impl Drop for ConnectingReservation {
    fn drop(&mut self) {
        if self.active {
            let mut guard = self
                .reservations
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            guard.remove(&self.peer_id);
            self.active = false;
            if let Some(notify) = &self.release_notify {
                notify.notify_waiters();
            }
        }
    }
}

/// Inbound video state of one call connection. Owned by that connection's
/// receiver tasks: sequence numbers restart on every new connection, so a
/// reconnect naturally gets a fresh buffer and nothing needs cleaning up.
#[derive(Default)]
struct VideoReceiveState {
    reorder: VideoReorderBuffer,
    last_keyframe_request: Option<std::time::Instant>,
}

/// Peer-opened bidi streams collected while waiting for its `CallAuth`; they
/// are handed to the stream receivers once the peer is admitted.
#[derive(Default)]
struct PreAuthStreams {
    chat: Option<RecvStream>,
    control: Option<RecvStream>,
    dm: Option<(SendStream, RecvStream)>,
    seen: HashSet<u8>,
}

/// Result of the ghost-call gate rejecting a call connection. An outbound
/// dial is our own attempt (`join_call`, mesh auto-dial, reconnect), so it
/// fails visibly instead of looking like a successful join; an inbound one
/// is simply turned away.
fn call_gate_rejection(direction: ConnectionDirection) -> Result<()> {
    match direction {
        ConnectionDirection::Outbound => anyhow::bail!("no active call session"),
        ConnectionDirection::Inbound => Ok(()),
    }
}

const RECEIVER_KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerConnectionPath {
    pub peer_id: String,
    /// `"direct"` (UDP hole-punched), `"relay"` (relay-backed), or `"none"`.
    pub transport: String,
    /// Live RTT in milliseconds on the selected path, if available.
    pub rtt_ms: Option<u64>,
    /// `"call"` or `"dm"` indicating which connection was inspected.
    pub scope: Option<String>,
}

#[derive(Debug, Clone)]
struct SelectedPathSnapshot {
    is_direct: bool,
    rtt_ms: Option<u64>,
    lost_packets: u64,
    lost_bytes: u64,
    path_key: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct NetworkPeerStats {
    pub peer_id: String,
    pub rtt_ms: u64,
    pub lost_packets: u64,
    pub lost_bytes: u64,
    pub datagram_send_buffer_space: usize,
    /// Identity of the selected path (id + remote address); changes on a
    /// direct ↔ relay switch.
    pub path_key: Option<String>,
}

#[derive(Debug, Clone)]
struct PeerTicketRecord {
    ticket: String,
    last_updated_ms: u64,
    last_dial_failed_ms: Option<u64>,
    dial_failures: u32,
}

/// How `ConnectionManager::cleanup_peer` tears down a call peer entry.
#[derive(Debug, Clone, Copy, Default)]
struct PeerCleanup {
    /// Close the removed connection with this reason.
    close_reason: Option<&'static [u8]>,
    /// Only remove the entry if it still belongs to this connection.
    connection_id: Option<usize>,
    /// Keep the cached ticket so the peer can be re-dialed.
    preserve_ticket: bool,
    /// Don't announce a disconnect: a replacement is taking over the peer.
    silent: bool,
}

/// Accepts the peer's bidi streams of a new call connection until its
/// control stream presents a valid `CallAuth` (first frame), bounded by
/// `CALL_AUTH_TIMEOUT` overall. Chat/DM streams that arrive first are kept
/// for the receivers. Errors describe why the peer was rejected.
async fn await_peer_call_auth(
    connection: &Connection,
    peer_id: &str,
    local_id: &str,
    room_secret: &[u8; 32],
) -> std::result::Result<PreAuthStreams, String> {
    let deadline = tokio::time::Instant::now() + CALL_AUTH_TIMEOUT;
    let timed_out = || "timed out waiting for CallAuth".to_string();
    let mut streams = PreAuthStreams::default();
    loop {
        let (send, mut recv) = tokio::time::timeout_at(deadline, connection.accept_bi())
            .await
            .map_err(|_| timed_out())?
            .map_err(|e| format!("connection lost before CallAuth: {e}"))?;
        let mut type_buf = [0u8; 1];
        match tokio::time::timeout_at(deadline, recv.read_exact(&mut type_buf)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => continue,
            Err(_) => return Err(timed_out()),
        }
        let stream_type = type_buf[0];
        if !accept_call_bi_stream_type(&mut streams.seen, stream_type) {
            let _ = recv.stop(0u32.into());
            continue;
        }
        match stream_type {
            STREAM_CHAT => streams.chat = Some(recv),
            STREAM_DM => streams.dm = Some((send, recv)),
            _ => {
                let frame = tokio::time::timeout_at(
                    deadline,
                    crate::messages::read_framed(&mut recv, MAX_CONTROL_FRAME_BYTES),
                )
                .await
                .map_err(|_| timed_out())?
                .map_err(|e| format!("control stream failed before CallAuth: {e}"))?
                .ok_or_else(|| "control stream closed before CallAuth".to_string())?;
                return match serde_json::from_slice::<ControlAction>(&frame) {
                    Ok(ControlAction::CallAuth { mac })
                        if call_auth::verify_auth_mac(room_secret, peer_id, local_id, &mac) =>
                    {
                        streams.control = Some(recv);
                        Ok(streams)
                    }
                    Ok(ControlAction::CallAuth { .. }) => Err("invalid CallAuth MAC".to_string()),
                    _ => Err("first control frame was not CallAuth".to_string()),
                };
            }
        }
    }
}

/// Everything a peer-opened bidi stream of a call connection needs.
#[derive(Clone)]
struct CallStreamContext {
    manager: ConnectionManager,
    peer_id: String,
    connection: Connection,
    direction: ConnectionDirection,
    last_activity_ms: Arc<AtomicU64>,
}

impl CallStreamContext {
    async fn serve(self, stream_type: u8, send: Option<SendStream>, mut recv: RecvStream) {
        let connection_id = self.connection.stable_id();
        // For incoming DM streams, store the send side so we can reply, and
        // emit DmConnected if this is a new DM peer.
        if stream_type == STREAM_DM {
            let Some(send) = send else {
                return;
            };
            let registration = self
                .manager
                .register_dm_stream_on_call_connection(
                    &self.peer_id,
                    self.connection.clone(),
                    self.direction,
                    send,
                )
                .await;
            match registration {
                DmDecision::Store => {}
                DmDecision::DrainDuplicate | DmDecision::StopDuplicateStream => {
                    drain_duplicate_dm_frame_once(&mut recv, &self.peer_id, &self.manager).await;
                    let _ = recv.stop(0u32.into());
                    return;
                }
                DmDecision::CloseDuplicate => {
                    let _ = recv.stop(0u32.into());
                    return;
                }
            }
        }
        let failed = self
            .manager
            .handle_bi_stream(stream_type, &self.peer_id, recv, &self.last_activity_ms)
            .await;
        // The peer reset its DM stream on this call connection (its write
        // stalled) and has dropped the DM path; it can't reopen one here (one
        // stream per type), so drop ours too or a redial would lose
        // arbitration to it.
        if failed && stream_type == STREAM_DM {
            self.manager
                .cleanup_dm(&self.peer_id, None, Some(connection_id))
                .await;
        }
    }
}

#[cfg(test)]
pub(crate) const TEST_ROOM_SECRET: [u8; 32] = [0x5a; 32];

#[derive(Clone)]
pub struct ConnectionManager {
    peers: Arc<Mutex<HashMap<String, PeerConnection>>>,
    dm_peers: Arc<Mutex<HashMap<String, DmPeerConnection>>>,
    call_connecting: Arc<StdMutex<HashSet<String>>>,
    dm_connecting: Arc<StdMutex<HashSet<String>>>,
    /// Woken whenever a DM connect attempt finishes (reservation released) or
    /// a DM connection is stored — lets waiters block instead of polling.
    dm_connect_done: Arc<Notify>,
    /// Set once at startup (`set_endpoint`), before any connection exists.
    endpoint: Arc<OnceLock<iroh::Endpoint>>,
    latest_ticket: Arc<Mutex<Option<String>>>,
    peer_tickets: Arc<Mutex<HashMap<String, PeerTicketRecord>>>,
    event_tx: EventBus,
    audio_media_tx: broadcast::Sender<AudioPacket>,
    video_media_tx: broadcast::Sender<VideoPacket>,
    /// Set once at startup (`set_presence`).
    presence: Arc<OnceLock<Arc<crate::presence::PresenceManager>>>,
    /// Room secret of the call we deliberately created or joined
    /// (create_call / join_call) and haven't cancelled or fully left yet.
    /// `None` = no call: every call connection is rejected. Otherwise a peer
    /// is only admitted after proving it holds this secret (`CallAuth`).
    /// DM/presence/file streams are unaffected.
    active_call: Arc<StdMutex<Option<[u8; 32]>>>,
    /// Peers we sent a CallInvite to and are still waiting on. A CallDecline
    /// only closes our call session when it comes from one of them while
    /// nobody has joined yet — a stray decline (or one for a third-party
    /// invite sent mid-call) must not shut the gate on a live call.
    pending_invitee: Arc<StdMutex<HashSet<String>>>,
    /// Peers whose stale call connection was evicted to make room for a
    /// replacement that is still being set up, mapped to the `stable_id` of
    /// that replacement. Their `PeerDisconnected` is withheld so a reconnect
    /// doesn't look like the peer left; it is emitted only if the replacement
    /// fails (see `setup_connection`). Keyed by connection so a concurrent,
    /// unrelated setup attempt for the same peer can't clear or emit it.
    replacing_peers: Arc<StdMutex<HashMap<String, usize>>>,
    /// Recently-seen DM `Text` message ids per peer, for ack + dedup. Bounded
    /// per peer so a chatty (or malicious) peer can't grow this unbounded.
    recent_dm_ids: Arc<Mutex<RecentDmIds>>,
    /// SQLite store: contacts/trust states, DM history and the outbox.
    storage: Storage,
    /// Bounds concurrent mesh auto-dials from `PeerAnnounce`.
    mesh_dial_permits: Arc<Semaphore>,
    /// Keep loopback/private addresses in announced tickets (local tests).
    allow_private_announce_ips: bool,
    /// Peers whose outbox is being flushed right now.
    outbox_flushing: Arc<StdMutex<HashSet<String>>>,
    /// Per-layer IDR requests, coalesced across peers.
    keyframe_gate: Arc<StdMutex<KeyframeGate>>,
    /// Set once at startup (`set_blobs`), for auto-fetching incoming voice notes.
    blobs: Arc<OnceLock<(crate::blobs::BlobsService, std::path::PathBuf)>>,
}

impl std::fmt::Debug for ConnectionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionManager").finish()
    }
}

impl ConnectionManager {
    fn current_timestamp_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    pub fn new(
        event_tx: EventBus,
        audio_media_tx: broadcast::Sender<AudioPacket>,
        video_media_tx: broadcast::Sender<VideoPacket>,
        latest_ticket: Arc<Mutex<Option<String>>>,
        storage: Storage,
    ) -> Self {
        Self {
            peers: Arc::new(Mutex::new(HashMap::new())),
            dm_peers: Arc::new(Mutex::new(HashMap::new())),
            call_connecting: Arc::new(StdMutex::new(HashSet::new())),
            dm_connecting: Arc::new(StdMutex::new(HashSet::new())),
            dm_connect_done: Arc::new(Notify::new()),
            endpoint: Arc::new(OnceLock::new()),
            latest_ticket,
            peer_tickets: Arc::new(Mutex::new(HashMap::new())),
            event_tx,
            audio_media_tx,
            video_media_tx,
            presence: Arc::new(OnceLock::new()),
            active_call: Arc::new(StdMutex::new(None)),
            pending_invitee: Arc::new(StdMutex::new(HashSet::new())),
            replacing_peers: Arc::new(StdMutex::new(HashMap::new())),
            recent_dm_ids: Arc::new(Mutex::new(RecentDmIds::default())),
            storage,
            mesh_dial_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_MESH_DIALS)),
            allow_private_announce_ips: cfg!(test),
            outbox_flushing: Arc::new(StdMutex::new(HashSet::new())),
            keyframe_gate: Arc::new(StdMutex::new(KeyframeGate::default())),
            blobs: Arc::new(OnceLock::new()),
        }
    }

    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    pub fn event_bus(&self) -> &EventBus {
        &self.event_tx
    }

    fn lock_active_call(&self) -> std::sync::MutexGuard<'_, Option<[u8; 32]>> {
        self.active_call
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn lock_pending_invitees(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.pending_invitee
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Sets (or clears) the active call's room secret. Clearing also forgets
    /// outstanding invites.
    pub fn set_active_call(&self, room_secret: Option<[u8; 32]>) {
        let clearing = room_secret.is_none();
        *self.lock_active_call() = room_secret;
        if clearing {
            self.lock_pending_invitees().clear();
        }
    }

    /// The active call's room secret, if a call session is open.
    pub fn active_call_secret(&self) -> Option<[u8; 32]> {
        *self.lock_active_call()
    }

    /// Opens a call session (or keeps the current one): returns its room
    /// secret and whether it was newly created, so a caller can roll back
    /// only what it opened.
    pub fn begin_call_session(&self) -> ([u8; 32], bool) {
        let mut guard = self.lock_active_call();
        match *guard {
            Some(secret) => (secret, false),
            None => {
                let secret = call_auth::generate_room_secret();
                *guard = Some(secret);
                (secret, true)
            }
        }
    }

    /// Closes the call session after a failed create/join, unless a call
    /// peer is (still) connected — the gate must never stay open on error,
    /// but a working call must not be torn down by a failed extra dial.
    pub async fn rollback_call_session(&self, room_secret: [u8; 32]) {
        if self.peer_count().await == 0 {
            let mut guard = self.lock_active_call();
            if *guard == Some(room_secret) {
                *guard = None;
                drop(guard);
                self.lock_pending_invitees().clear();
            }
        }
    }

    /// Test shim for the pre-auth API: `true` opens a session with a fixed
    /// room secret shared by every test manager, `false` closes it.
    #[cfg(test)]
    pub fn set_call_session_active(&self, active: bool) {
        self.set_active_call(active.then_some(TEST_ROOM_SECRET));
    }

    /// Handles a CallDecline from `peer_id`: closes the call session only if
    /// it answers our last outstanding invite and no call peer is connected.
    /// Returns whether `peer_id` was actually a pending invitee.
    async fn handle_call_decline(&self, peer_id: &str) -> bool {
        let (was_invited, close) = {
            let mut invitees = self.lock_pending_invitees();
            let removed = invitees.remove(peer_id);
            (removed, removed && invitees.is_empty())
        };
        if close && self.peer_count().await == 0 {
            self.set_active_call(None);
        }
        was_invited
    }

    pub(crate) fn record_pending_invitee(&self, peer_id: &str) {
        self.lock_pending_invitees().insert(peer_id.to_string());
    }

    #[cfg(test)]
    fn is_call_session_active(&self) -> bool {
        self.lock_active_call().is_some()
    }

    /// Installs the endpoint. Called once at startup; later calls are ignored.
    pub fn set_endpoint(&self, endpoint: iroh::Endpoint) {
        if self.endpoint.set(endpoint).is_err() {
            tracing::warn!("ConnectionManager endpoint already set; ignoring");
        }
    }

    /// Installs the presence manager. Called once at startup; later calls are
    /// ignored.
    pub fn set_presence(&self, presence: Arc<crate::presence::PresenceManager>) {
        if self.presence.set(presence).is_err() {
            tracing::warn!("ConnectionManager presence already set; ignoring");
        }
    }

    /// Installs the blob service and voice-notes directory for automatic
    /// incoming voice note downloads.
    pub fn set_blobs(&self, blobs: crate::blobs::BlobsService, voice_notes_dir: std::path::PathBuf) {
        if self.blobs.set((blobs, voice_notes_dir)).is_err() {
            tracing::warn!("ConnectionManager blobs already set; ignoring");
        }
    }

    async fn local_node_id(&self) -> Option<String> {
        self.endpoint
            .get()
            .map(|endpoint| endpoint.id().to_string())
    }

    fn emit_peer_connection_status(
        &self,
        peer_id: impl Into<String>,
        status: PeerConnectionKind,
        reason: Option<String>,
    ) {
        let _ = self.event_tx.send(Event::PeerConnectionStatusChanged {
            peer_id: peer_id.into(),
            status,
            reason,
        });
    }

    #[cfg(test)]
    async fn reserve_call_connecting(&self, peer_id: &str) -> bool {
        self.call_connecting
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(peer_id.to_string())
    }

    fn reserve_call_connecting_guard(&self, peer_id: &str) -> Option<ConnectingReservation> {
        ConnectingReservation::try_reserve(self.call_connecting.clone(), peer_id, None)
    }

    #[cfg(test)]
    async fn clear_call_connecting(&self, peer_id: &str) {
        self.call_connecting
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(peer_id);
    }

    async fn call_peer_connected(&self, peer_id: &str) -> bool {
        self.peers.lock().await.contains_key(peer_id)
    }

    /// Whether a usable DM path to `peer_id` exists. Never waits on the send
    /// slot's lock (a writer may hold it for up to `DM_WRITE_TIMEOUT`): the
    /// attached flag mirrors whether the slot holds a stream.
    pub async fn dm_peer_connected(&self, peer_id: &str) -> bool {
        let dm_peers = self.dm_peers.lock().await;
        dm_peers.get(peer_id).is_some_and(|peer| {
            peer.connection.close_reason().is_none() && peer.dm_send_attached.load(Ordering::Acquire)
        })
    }

    /// True if the existing call entry for `peer_id` was established before the
    /// most recent gossip NeighborUp for that peer — i.e. the remote restarted
    /// and the entry we hold is stale even though QUIC's idle timeout hasn't
    /// fired yet. Mirrors `dm_entry_predates_recent_rejoin` for the call path.
    async fn call_entry_predates_recent_rejoin(&self, peer_id: &str) -> bool {
        let established_at = {
            let peers = self.peers.lock().await;
            peers.get(peer_id).map(|p| p.established_at)
        };
        let Some(established_at) = established_at else {
            return false;
        };
        let Some(presence) = self.presence.get() else {
            return false;
        };
        match presence.last_neighbor_up(peer_id).await {
            Some(up_at) => up_at > established_at,
            None => false,
        }
    }

    /// Evict a stale call peer entry (closing the old connection) without
    /// forgetting its ticket, so a reconnect can proceed immediately.
    async fn evict_stale_call_peer(
        &self,
        peer_id: &str,
        expected_connection_id: usize,
        candidate_connection_id: usize,
        reason: &'static [u8],
    ) {
        let evicted = self
            .cleanup_peer(
                peer_id,
                PeerCleanup {
                    close_reason: Some(reason),
                    connection_id: Some(expected_connection_id),
                    // Reconnecting peer: keep its ticket, and don't announce
                    // a disconnect — the replacement takes over.
                    preserve_ticket: true,
                    silent: true,
                },
            )
            .await;
        if evicted {
            self.replacing_peers
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(peer_id.to_string(), candidate_connection_id);
            self.emit_peer_connection_status(
                peer_id,
                PeerConnectionKind::Reconnecting,
                Some("replacing stale connection".to_string()),
            );
        }
    }

    async fn should_accept_call_connection(
        &self,
        peer_id: &str,
        direction: ConnectionDirection,
        candidate_connection_id: usize,
    ) -> bool {
        let local_node_id = self.local_node_id().await;

        let probe = {
            let peers = self.peers.lock().await;
            peers.get(peer_id).map(|existing| {
                (
                    existing.connection.close_reason().is_some(),
                    existing.direction,
                    existing.connection_status.clone(),
                    existing.connection.stable_id(),
                )
            })
        };

        let Some((conn_closed, existing_direction, existing_status, existing_conn_id)) = probe
        else {
            return true;
        };

        // The closed() cleanup task may not have fired yet; treat a dead
        // connection as already evicted so a returning peer isn't rejected
        // during the QUIC idle-timeout window.
        if conn_closed {
            self.evict_stale_call_peer(
                peer_id,
                existing_conn_id,
                candidate_connection_id,
                CLOSE_STALE_CALL_CONNECTION,
            )
            .await;
            return true;
        }

        // Gossip presence saw the peer rejoin after this entry was established
        // — the remote restarted and its old QUIC connection is dead on its
        // side. Prefer the new inbound and evict the stale entry instead of
        // rejecting it via the lexicographic tiebreak. Same trigger as the DM
        // path: a NeighborUp newer than the entry. (A merely *recent*
        // NeighborUp is not evidence — initial presence is recent too.)
        if matches!(direction, ConnectionDirection::Inbound)
            && self.call_entry_predates_recent_rejoin(peer_id).await
        {
            self.evict_stale_call_peer(
                peer_id,
                existing_conn_id,
                candidate_connection_id,
                CLOSE_PEER_REJOINED_GOSSIP,
            )
            .await;
            return true;
        }

        // A duplicate in the SAME direction can't be the crossed simultaneous-
        // dial race (those produce one inbound + one outbound). It means the
        // initiating side re-dialed, and it only does that once it considers
        // the old path dead — e.g. its CONNECTION_CLOSE to us was lost, which
        // QUIC does not retransmit. The newest connection wins; rejecting it
        // would strand both sides on a half-dead connection until idle timeout.
        if existing_direction == direction {
            self.evict_stale_call_peer(
                peer_id,
                existing_conn_id,
                candidate_connection_id,
                CLOSE_SUPERSEDED_BY_REDIAL,
            )
            .await;
            return true;
        }

        should_accept_call_connection_candidate(
            local_node_id.as_deref(),
            peer_id,
            existing_direction,
            &existing_status,
            direction,
        )
    }

    async fn upsert_peer_ticket(&self, peer_id: &str, ticket: &str) -> bool {
        let mut tickets = self.peer_tickets.lock().await;
        match tickets.get_mut(peer_id) {
            Some(existing) if existing.ticket == ticket => false,
            Some(existing) => {
                existing.ticket = ticket.to_string();
                existing.last_updated_ms = Self::current_timestamp_ms();
                existing.last_dial_failed_ms = None;
                existing.dial_failures = 0;
                true
            }
            None => {
                // Cap the cache: gossip-announced peers that never connect are
                // only removed on explicit disconnect, so without a bound the
                // map grows for the lifetime of the process. Evict the stalest.
                const MAX_PEER_TICKETS: usize = 256;
                if tickets.len() >= MAX_PEER_TICKETS {
                    if let Some(stalest) = tickets
                        .iter()
                        .min_by_key(|(_, record)| record.last_updated_ms)
                        .map(|(id, _)| id.clone())
                    {
                        tickets.remove(&stalest);
                    }
                }
                tickets.insert(
                    peer_id.to_string(),
                    PeerTicketRecord {
                        ticket: ticket.to_string(),
                        last_updated_ms: Self::current_timestamp_ms(),
                        last_dial_failed_ms: None,
                        dial_failures: 0,
                    },
                );
                true
            }
        }
    }

    async fn record_peer_ticket_dial_failure(&self, peer_id: &str) {
        let now = Self::current_timestamp_ms();
        let mut tickets = self.peer_tickets.lock().await;
        if let Some(record) = tickets.get_mut(peer_id) {
            record.last_dial_failed_ms = Some(now);
            record.dial_failures = record.dial_failures.saturating_add(1);
        }
    }

    async fn latest_self_announce_action(&self) -> Option<ControlAction> {
        let ticket = self.latest_ticket.lock().await.clone()?;
        self.self_announce_action(ticket).await
    }

    async fn self_announce_action(&self, ticket: String) -> Option<ControlAction> {
        let own_id = self.endpoint.get()?.id().to_string();
        Some(ControlAction::PeerAnnounce {
            peer_id: own_id,
            ticket,
        })
    }

    pub async fn send_self_announce_to_all(&self, ticket: String) {
        let Some(announce_self) = self.self_announce_action(ticket).await else {
            return;
        };

        let peer_ids: Vec<String> = {
            let peers = self.peers.lock().await;
            peers.keys().cloned().collect()
        };
        self.send_control_to_many(&peer_ids, &announce_self).await;
    }

    /// Sends one control action to several peers concurrently, so a peer with
    /// a stalled control stream can't hold up the healthy ones.
    async fn send_control_to_many(&self, peer_ids: &[String], action: &ControlAction) {
        futures_util::future::join_all(
            peer_ids
                .iter()
                .map(|peer_id| self.send_control(peer_id, action)),
        )
        .await;
    }

    pub async fn peer_count(&self) -> usize {
        self.peers.lock().await.len()
    }

    /// A call is set up or running (a relay switch would cut it).
    pub async fn in_call(&self) -> bool {
        self.active_call_secret().is_some() || self.peer_count().await > 0
    }

    /// High-layer profile for the call size: (bitrate_bps, fps, max_width,
    /// max_height). Peers that can't take it get the fixed Low layer
    /// (`quality::LOW_LAYER_PROFILE`) instead of everyone being scaled down.
    pub fn quality_profile_for_peers(count: usize) -> (u32, u32, u32, u32) {
        match count {
            0..=2 => (850_000, 24, 1280, 720),
            3 => (700_000, 20, 960, 540),
            _ => (600_000, 20, 960, 540),
        }
    }

    fn emit_quality_profile_if_changed(old_count: usize, new_count: usize, event_tx: &EventBus) {
        let old_profile = Self::quality_profile_for_peers(old_count);
        let new_profile = Self::quality_profile_for_peers(new_count);
        if old_profile == new_profile {
            return;
        }
        let (bitrate, fps, w, h) = new_profile;
        let _ = event_tx.send(Event::QualityProfileChanged {
            peer_count: new_count,
            bitrate_bps: bitrate,
            fps,
            max_width: w,
            max_height: h,
        });
    }

    pub async fn handle_incoming(&self, connection: Connection) -> Result<()> {
        let peer_id = connection.remote_id().to_string();
        tracing::info!("Setting up incoming connection from {peer_id}");
        self.setup_connection(peer_id, connection, ConnectionDirection::Inbound)
            .await
    }

    pub async fn connect_to_peer(
        &self,
        endpoint: &iroh::Endpoint,
        addr: iroh::EndpointAddr,
    ) -> Result<String> {
        crate::node::validate_relay_addr(&addr)?;
        self.connect_to_peer_with_timeout(endpoint, addr, CALL_DIAL_TIMEOUT)
            .await
    }

    pub async fn connect_to_peer_with_ticket(
        &self,
        endpoint: &iroh::Endpoint,
        ticket: &str,
    ) -> Result<String> {
        let endpoint_ticket = crate::node::parse_external_ticket(ticket)?;
        let addr = endpoint_ticket.endpoint_addr().clone();
        let peer_id = addr.id.to_string();
        self.upsert_peer_ticket(&peer_id, ticket).await;

        let mut result = self.connect_to_peer(endpoint, addr.clone()).await;
        if result.is_err() {
            // One quick retry for the initial join dial — covers a peer whose
            // relay path hasn't finished settling without leaving the user to
            // manually retry a failed join.
            tokio::time::sleep(INITIAL_DIAL_RETRY_BACKOFF).await;
            result = self.connect_to_peer(endpoint, addr).await;
        }
        if result.is_err() {
            self.record_peer_ticket_dial_failure(&peer_id).await;
        }
        result
    }

    async fn connect_to_peer_with_timeout(
        &self,
        endpoint: &iroh::Endpoint,
        addr: iroh::EndpointAddr,
        timeout: Duration,
    ) -> Result<String> {
        crate::node::validate_relay_addr(&addr)?;
        let peer_id = addr.id.to_string();

        if self.call_peer_connected(&peer_id).await {
            return Ok(peer_id);
        }
        let Some(_reservation) = self.reserve_call_connecting_guard(&peer_id) else {
            if self.call_peer_connected(&peer_id).await {
                return Ok(peer_id);
            }
            anyhow::bail!("connection already in progress for peer {peer_id}");
        };

        self.emit_peer_connection_status(&peer_id, PeerConnectionKind::Connecting, None);

        let result = async {
            let connection = dial_peer_with_timeout(
                endpoint,
                addr,
                crate::node::NAFAQ_ALPN,
                timeout,
                "timed out dialing peer",
            )
            .await?;
            self.setup_outgoing_connection(connection).await
        }
        .await;

        if let Err(err) = &result {
            if self.call_peer_connected(&peer_id).await {
                return Ok(peer_id);
            }
            self.emit_peer_connection_status(
                &peer_id,
                PeerConnectionKind::Failed,
                Some(err.to_string()),
            );
        }

        result
    }

    async fn setup_outgoing_connection(&self, connection: Connection) -> Result<String> {
        let peer_id = connection.remote_id().to_string();
        tracing::info!("Connected to peer {peer_id}");
        self.setup_connection(peer_id.clone(), connection, ConnectionDirection::Outbound)
            .await?;
        Ok(peer_id)
    }

    async fn setup_connection(
        &self,
        peer_id: String,
        connection: Connection,
        direction: ConnectionDirection,
    ) -> Result<()> {
        let connection_id = connection.stable_id();
        let result = self
            .setup_connection_inner(peer_id.clone(), connection, direction)
            .await;
        // Only the attempt that performed the eviction may resolve it.
        let was_replacing = {
            let mut replacing = self
                .replacing_peers
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let ours = replacing.get(&peer_id) == Some(&connection_id);
            if ours {
                replacing.remove(&peer_id);
            }
            ours
        };
        if was_replacing && !self.call_peer_connected(&peer_id).await {
            // The old connection was evicted but the replacement never made
            // it in: now the peer really is gone.
            self.event_tx.send(Event::PeerDisconnected {
                peer_id: peer_id.clone(),
            });
            self.emit_peer_connection_status(
                &peer_id,
                PeerConnectionKind::Disconnected,
                Some("replacement connection failed".to_string()),
            );
        }
        result
    }

    async fn setup_connection_inner(
        &self,
        peer_id: String,
        connection: Connection,
        direction: ConnectionDirection,
    ) -> Result<()> {
        // Ghost-call gate: a call connection with no locally active call
        // session (never created/joined one, or it was cancelled/ended) is
        // rejected outright — regardless of any per-peer duplicate/replace
        // logic below. This applies to outbound connections too: a mesh
        // auto-dial or reconnect that was in flight when the call ended must
        // not resurrect it. Re-checked under the peers lock right before
        // insertion (below), since stream setup awaits in between.
        // DM/presence/file streams don't go through this path at all.
        let Some(room_secret) = self.active_call_secret() else {
            tracing::info!(
                "Rejecting {direction:?} call connection with {peer_id}: no active call session"
            );
            connection.close(0u32.into(), CLOSE_CALL_NOT_ACTIVE);
            return call_gate_rejection(direction);
        };
        let Some(local_id) = self.local_node_id().await else {
            connection.close(0u32.into(), CLOSE_CALL_NOT_ACTIVE);
            anyhow::bail!("endpoint not initialized");
        };

        // Keep the transport-level uni-stream cap (256) — do NOT raise it back
        // to thousands here, which reopened the unbounded-accept-task DoS the
        // transport config closes. 256 is ample headroom for pipelined video.

        let (chat_send, _) = open_typed_bi_stream(&connection, STREAM_CHAT, "chat").await?;
        chat_send.set_priority(10)?;

        let (mut control_send, _) =
            open_typed_bi_stream(&connection, STREAM_CONTROL, "control").await?;
        control_send.set_priority(100)?;

        // Prove we hold the room secret, then demand the same from the peer
        // BEFORE evicting any existing call peer or touching the peer map, so
        // an unauthenticated dial can never disconnect a live call peer.
        let auth = ControlAction::CallAuth {
            mac: call_auth::compute_auth_mac(&room_secret, &local_id, &peer_id),
        };
        let auth_frame = serde_json::to_vec(&auth)?;
        match tokio::time::timeout(
            CONTROL_WRITE_TIMEOUT,
            crate::messages::write_framed(&mut control_send, &auth_frame),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(e)) => anyhow::bail!("failed to send call auth to {peer_id}: {e}"),
            Err(_) => {
                connection.close(0u32.into(), CLOSE_CONTROL_STREAM_STALLED);
                anyhow::bail!("timed out sending call auth to {peer_id}");
            }
        }

        let pre_auth = match await_peer_call_auth(&connection, &peer_id, &local_id, &room_secret).await {
            Ok(streams) => streams,
            Err(reason) => {
                tracing::warn!("Rejecting {direction:?} call connection with {peer_id}: {reason}");
                connection.close(0u32.into(), CLOSE_CALL_AUTH_REJECTED);
                return match direction {
                    ConnectionDirection::Outbound => {
                        Err(anyhow::anyhow!("call authentication with {peer_id} failed: {reason}"))
                    }
                    ConnectionDirection::Inbound => Ok(()),
                };
            }
        };

        if !self
            .should_accept_call_connection(&peer_id, direction, connection.stable_id())
            .await
        {
            tracing::info!(
                "Closing duplicate {direction:?} call connection for peer {peer_id}; existing connection wins"
            );
            connection.close(0u32.into(), CLOSE_DUPLICATE_CALL_CONNECTION);
            return Ok(());
        }

        // A new connection has no reference chain yet.
        let pending_keyframe = Arc::new(AtomicBool::new(true));
        let peer_conn = PeerConnection {
            connection: connection.clone(),
            direction,
            chat_send: Arc::new(Mutex::new(Some(chat_send))),
            control_send: Arc::new(Mutex::new(Some(control_send))),
            video_writer: PeerVideoWriter::new(pending_keyframe.clone()),
            requested_video_layer: Arc::new(AtomicU8::new(0)),
            congestion_level: AtomicU8::new(0),
            effective_layer: AtomicU8::new(0),
            pending_keyframe,
            last_activity_ms: Arc::new(AtomicU64::new(Self::current_timestamp_ms())),
            connection_status: PeerConnectionKind::Connected,
            established_at: std::time::Instant::now(),
            last_keyframe_request_ms: Arc::new(AtomicU64::new(0)),
            reconnect_attempted_ms: Arc::new(AtomicU64::new(0)),
            audio_sequence: Arc::new(AtomicU16::new(0)),
        };

        let video_writer = peer_conn.video_writer.clone();
        let last_activity_ms = peer_conn.last_activity_ms.clone();

        let (old_connection, old_count, new_count) = {
            let mut peers = self.peers.lock().await;
            // Last-moment gate, under the lock that end_call's teardown also
            // takes: the call may have ended (or a new one with a different
            // room started) while streams were being opened.
            if self.active_call_secret() != Some(room_secret) {
                drop(peers);
                tracing::info!(
                    "Rejecting {direction:?} call connection with {peer_id}: call ended during setup"
                );
                peer_conn
                    .connection
                    .close(0u32.into(), CLOSE_CALL_NOT_ACTIVE);
                return call_gate_rejection(direction);
            }
            let old = peers.len();
            let should_insert = match peers.get(&peer_id) {
                None => true,
                Some(existing) => should_accept_call_connection_candidate(
                    Some(local_id.as_str()),
                    &peer_id,
                    existing.direction,
                    &existing.connection_status,
                    direction,
                ),
            };

            if !should_insert {
                drop(peers);
                tracing::info!(
                    "Closing duplicate {direction:?} call connection for peer {peer_id}; existing connection wins"
                );
                peer_conn
                    .connection
                    .close(0u32.into(), CLOSE_DUPLICATE_CALL_CONNECTION);
                return Ok(());
            }

            let old_connection = peers
                .insert(peer_id.clone(), peer_conn)
                .map(|peer| peer.connection);
            (old_connection, old, peers.len())
        };

        if let Some(old_connection) = old_connection {
            old_connection.close(0u32.into(), CLOSE_REPLACED_CALL_CONNECTION);
        }

        video_writer.spawn(peer_id.clone(), connection.clone());

        self.event_tx.send(Event::PeerConnected {
            peer_id: peer_id.clone(),
        });
        self.emit_peer_connection_status(&peer_id, PeerConnectionKind::Connected, None);

        Self::emit_quality_profile_if_changed(old_count, new_count, &self.event_tx);

        self.spawn_stream_receivers(peer_id.clone(), connection, direction, last_activity_ms, pre_auth);

        let capabilities = ControlAction::Capabilities {
            gop_video: true,
            simulcast: true,
        };
        let _ = self.send_control(&peer_id, &capabilities).await;

        if let Some(announce_self) = self.latest_self_announce_action().await {
            let _ = self.send_control(&peer_id, &announce_self).await;
        }

        // Only relay tickets of peers that are in the call right now — the
        // cache also holds tickets of peers from earlier calls (kept for
        // redial), which must not leak into this one.
        let current_peer_ids: HashSet<String> = self.peers.lock().await.keys().cloned().collect();
        let stored_tickets: Vec<(String, String)> = {
            let tickets = self.peer_tickets.lock().await;
            tickets_to_announce(&tickets, &current_peer_ids, &peer_id)
        };
        for (stored_id, stored_ticket) in stored_tickets {
            let announce = ControlAction::PeerAnnounce {
                peer_id: stored_id,
                ticket: stored_ticket,
            };
            let _ = self.send_control(&peer_id, &announce).await;
        }

        Ok(())
    }

    /// Remove a call peer entry and tear down what hangs off it. Returns
    /// whether an entry was removed.
    async fn cleanup_peer(&self, peer_id: &str, opts: PeerCleanup) -> bool {
        let (removed, old_count, new_count) = {
            let mut peers = self.peers.lock().await;
            let old = peers.len();
            let should_remove = peers.get(peer_id).is_some_and(|peer| {
                opts.connection_id
                    .is_none_or(|id| peer.connection.stable_id() == id)
            });
            let removed = if should_remove {
                peers.remove(peer_id)
            } else {
                None
            };
            (removed, old, peers.len())
        };

        // Keep the cached ticket when the connection merely dropped (QUIC idle
        // timeout) so the liveness/reconnect path can still re-dial the peer.
        // Forget it on a deliberate teardown (user ended the call, or the peer
        // was given up on after exhausting reconnect attempts) — even when the
        // entry is already gone (the close watcher may have removed it first),
        // or a stale ticket would be announced to every future call peer. A
        // connection-scoped cleanup that lost the race to a newer connection
        // must leave the ticket alone: it belongs to the live entry.
        if !opts.preserve_ticket && (removed.is_some() || opts.connection_id.is_none()) {
            self.peer_tickets.lock().await.remove(peer_id);
        }

        let Some(peer) = removed else {
            return false;
        };

        if let Some(reason) = opts.close_reason {
            peer.connection.close(0u32.into(), reason);
        }

        // A SharedCall DM rides the QUIC connection we just tore down; no DM
        // cleanup path observes call teardowns, so evict it here or the entry
        // lingers pointing at a closed connection and DmDisconnected is never
        // emitted, leaving the frontend's DM session in limbo.
        let dead_connection_id = peer.connection.stable_id();
        let shared_dm_dead = {
            let dm_peers = self.dm_peers.lock().await;
            dm_peers.get(peer_id).is_some_and(|dm| {
                dm.ownership == DmConnectionOwnership::SharedCall
                    && dm.connection.stable_id() == dead_connection_id
            })
        };
        if shared_dm_dead {
            self.cleanup_dm(peer_id, None, Some(dead_connection_id))
                .await;
        }

        if !opts.silent {
            self.event_tx.send(Event::PeerDisconnected {
                peer_id: peer_id.to_string(),
            });
            self.emit_peer_connection_status(
                peer_id,
                PeerConnectionKind::Disconnected,
                opts.close_reason
                    .map(|reason| String::from_utf8_lossy(reason).to_string()),
            );
            Self::emit_quality_profile_if_changed(old_count, new_count, &self.event_tx);
        }

        true
    }

    pub async fn handle_peer_announce(
        &self,
        sender_id: &str,
        announced_peer_id: String,
        ticket: String,
    ) {
        // Strips loopback/private addresses: a call peer must not be able to
        // make us dial into our own LAN.
        let (endpoint_ticket, ticket) =
            match call_auth::sanitized_announced_ticket(&ticket, self.allow_private_announce_ips) {
                Ok(validated) => validated,
                Err(e) => {
                    tracing::warn!("Mesh: rejected ticket for {announced_peer_id}: {e}");
                    return;
                }
            };
        let addr = endpoint_ticket.endpoint_addr().clone();

        // The ticket is what gets cached, relayed and dialed, so it — not the
        // peer-supplied id — decides who this announce is about. A mismatch
        // would let one peer poison another peer's cached ticket.
        if addr.id.to_string() != announced_peer_id {
            tracing::warn!(
                "Mesh: rejected announce from {sender_id}: ticket is for {}, not {announced_peer_id}",
                addr.id
            );
            return;
        }
        let is_self = self.endpoint.get().is_some_and(|ep| addr.id == ep.id());
        if is_self {
            return;
        }

        let ticket_changed = self.upsert_peer_ticket(&announced_peer_id, &ticket).await;
        if !ticket_changed {
            return;
        }

        let relay_targets: Vec<String> = {
            let peers = self.peers.lock().await;
            relay_targets_for_announce(peers.keys(), sender_id, &announced_peer_id)
        };
        let announce = ControlAction::PeerAnnounce {
            peer_id: announced_peer_id.clone(),
            ticket: ticket.clone(),
        };
        self.send_control_to_many(&relay_targets, &announce).await;

        let already_connected = self.peers.lock().await.contains_key(&announced_peer_id);
        if already_connected {
            return;
        }

        let Some(ep) = self.endpoint.get().cloned() else {
            return;
        };

        let manager = self.clone();
        let permits = self.mesh_dial_permits.clone();
        tokio::spawn(async move {
            // At most MAX_CONCURRENT_MESH_DIALS auto-dials at once: a burst
            // of announces can't fan out into unbounded parallel dials.
            let Ok(_permit) = permits.acquire_owned().await else {
                return;
            };
            if manager.peers.lock().await.contains_key(&announced_peer_id) {
                return;
            }
            match manager
                .connect_to_peer_with_timeout(&ep, addr, MESH_DIAL_TIMEOUT)
                .await
            {
                Ok(_) => {
                    tracing::info!("Mesh: auto-connected to announced peer {announced_peer_id}")
                }
                Err(e) => {
                    tracing::warn!("Mesh: failed to auto-connect to {announced_peer_id}: {e}");
                    manager
                        .record_peer_ticket_dial_failure(&announced_peer_id)
                        .await;
                }
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn available_mesh_dial_permits(&self) -> usize {
        self.mesh_dial_permits.available_permits()
    }

    /// `last_activity_ms` is this connection's entry's liveness counter; the
    /// receivers bump it directly instead of looking the peer up per packet.
    /// `pre_auth` holds the bidi streams accepted during the auth handshake.
    fn spawn_stream_receivers(
        &self,
        peer_id: String,
        connection: Connection,
        direction: ConnectionDirection,
        last_activity_ms: Arc<AtomicU64>,
        pre_auth: PreAuthStreams,
    ) {
        let connection_id = connection.stable_id();

        // Uni streams: one video frame per stream.
        {
            let manager = self.clone();
            let peer_id = peer_id.clone();
            let connection = connection.clone();
            let last_activity_ms = last_activity_ms.clone();
            // Per-connection: dies with this connection's receiver tasks.
            let video_state = Arc::new(StdMutex::new(VideoReceiveState::default()));
            tokio::spawn(async move {
                loop {
                    match connection.accept_uni().await {
                        Ok(recv) => {
                            let manager = manager.clone();
                            let peer_id = peer_id.clone();
                            let video_state = video_state.clone();
                            let last_activity_ms = last_activity_ms.clone();
                            tokio::spawn(async move {
                                manager
                                    .handle_uni_stream(
                                        recv,
                                        &peer_id,
                                        &video_state,
                                        &last_activity_ms,
                                    )
                                    .await;
                            });
                        }
                        Err(_) => {
                            tracing::info!("Uni stream accept ended for peer {peer_id}");
                            break;
                        }
                    }
                }
            });
        }

        // Audio datagrams.
        {
            let manager = self.clone();
            let peer_id = peer_id.clone();
            let connection = connection.clone();
            let last_activity_ms = last_activity_ms.clone();
            tokio::spawn(async move {
                loop {
                    match connection.read_datagram().await {
                        Ok(data) => {
                            if let Some(packet) = AudioDatagram::decode(&data) {
                                crate::media_stats::bump(&crate::media_stats::STATS.audio_rx);
                                mark_active(&last_activity_ms);
                                let _ = manager.audio_media_tx.send(AudioPacket {
                                    peer_id: peer_id.clone(),
                                    connection_id,
                                    timestamp_ms: packet.timestamp_ms,
                                    sequence: packet.sequence,
                                    payload: packet.payload,
                                });
                            }
                        }
                        Err(e) => {
                            tracing::debug!("Datagram receive ended for peer {peer_id}: {e}");
                            break;
                        }
                    }
                }
            });
        }

        // Close watcher.
        {
            let manager = self.clone();
            let peer_id = peer_id.clone();
            let connection = connection.clone();
            tokio::spawn(async move {
                let close_reason = connection.closed().await;
                tracing::info!("Connection closed for peer {peer_id}: {close_reason}");

                // A broken path (e.g. a silent QUIC idle-timeout: the network
                // dropped, nobody hung up) gets a reconnect attempt instead of
                // an immediate teardown. Only a real hang-up forgets the
                // ticket; replacement/arbitration closes keep it, since the
                // peer may well still be in the call.
                let disposition = classify_call_close(&close_reason);
                if disposition == CallCloseDisposition::Reconnect
                    && manager
                        .try_begin_peer_reconnect(&peer_id, connection_id)
                        .await
                {
                    return;
                }

                manager
                    .cleanup_peer(
                        &peer_id,
                        PeerCleanup {
                            connection_id: Some(connection_id),
                            preserve_ticket: disposition != CallCloseDisposition::ForgetTicket,
                            ..Default::default()
                        },
                    )
                    .await;
            });
        }

        let ctx = CallStreamContext {
            manager: self.clone(),
            peer_id,
            connection: connection.clone(),
            direction,
            last_activity_ms,
        };

        // Streams that arrived during the auth handshake.
        let PreAuthStreams {
            chat,
            control,
            dm,
            seen,
        } = pre_auth;
        if let Some(recv) = chat {
            tokio::spawn(ctx.clone().serve(STREAM_CHAT, None, recv));
        }
        if let Some(recv) = control {
            tokio::spawn(ctx.clone().serve(STREAM_CONTROL, None, recv));
        }
        if let Some((send, recv)) = dm {
            tokio::spawn(ctx.clone().serve(STREAM_DM, Some(send), recv));
        }

        // Bidi streams: chat, control and (rarely) DM. Each accepted stream is
        // handled in its own task with a bounded type read, so one peer
        // stream that never sends its type byte can't block the accept loop.
        let seen = Arc::new(StdMutex::new(seen));
        tokio::spawn(async move {
            loop {
                match ctx.connection.accept_bi().await {
                    Ok((send, mut recv)) => {
                        let ctx = ctx.clone();
                        let seen = seen.clone();
                        tokio::spawn(async move {
                            let mut type_buf = [0u8; 1];
                            match tokio::time::timeout(
                                STREAM_TYPE_READ_TIMEOUT,
                                recv.read_exact(&mut type_buf),
                            )
                            .await
                            {
                                Ok(Ok(())) => {}
                                _ => {
                                    let _ = recv.stop(0u32.into());
                                    return;
                                }
                            }
                            let stream_type = type_buf[0];
                            // A call connection carries exactly one chat,
                            // control and DM stream from the peer; anything
                            // beyond that (or an unknown type) would only buy
                            // the peer another reader task.
                            let accepted = accept_call_bi_stream_type(
                                &mut seen.lock().unwrap_or_else(|poison| poison.into_inner()),
                                stream_type,
                            );
                            if !accepted {
                                tracing::warn!(
                                    "Rejecting duplicate or unknown bi stream type {stream_type} from {}",
                                    ctx.peer_id
                                );
                                let _ = recv.stop(0u32.into());
                                return;
                            }
                            ctx.serve(stream_type, Some(send), recv).await;
                        });
                    }
                    Err(_) => {
                        tracing::info!("Bi stream accept ended for peer {}", ctx.peer_id);
                        break;
                    }
                }
            }
        });
    }

    /// Reads one peer-opened uni stream of a call connection: one video
    /// frame (`STREAM_VIDEO`) or a run of them (`STREAM_VIDEO_GOP`).
    async fn handle_uni_stream(
        &self,
        mut recv: RecvStream,
        peer_id: &str,
        video_state: &StdMutex<VideoReceiveState>,
        last_activity_ms: &AtomicU64,
    ) {
        let mut type_buf = [0u8; 1];
        // Bounded like the frame bodies below: a stream that never sends its
        // type byte must not pin this task.
        match tokio::time::timeout(VIDEO_FRAME_READ_TIMEOUT, recv.read_exact(&mut type_buf)).await {
            Ok(Ok(())) => {}
            _ => {
                let _ = recv.stop(0u32.into());
                return;
            }
        }
        // A read error means the sender abandoned the stream (reset) — the
        // reorder buffer handles the hole. Every read is bounded in size and
        // time, so a peer can't pin memory with stalled streams.
        match type_buf[0] {
            STREAM_VIDEO => {
                let read = tokio::time::timeout(
                    VIDEO_FRAME_READ_TIMEOUT,
                    recv.read_to_end(MAX_VIDEO_FRAME_BYTES + VIDEO_FRAME_HEADER_LEN),
                )
                .await;
                match read {
                    Ok(Ok(body)) => {
                        self.deliver_video_frame(peer_id, body, video_state, last_activity_ms)
                            .await
                    }
                    _ => {
                        let _ = recv.stop(0u32.into());
                    }
                }
            }
            STREAM_VIDEO_GOP => loop {
                match tokio::time::timeout(VIDEO_FRAME_READ_TIMEOUT, read_gop_frame(&mut recv)).await {
                    Ok(Ok(Some(body))) => {
                        self.deliver_video_frame(peer_id, body, video_state, last_activity_ms)
                            .await
                    }
                    Ok(Ok(None)) => break,
                    _ => {
                        let _ = recv.stop(0u32.into());
                        break;
                    }
                }
            },
            _ => {
                let _ = recv.stop(0u32.into());
            }
        }
    }

    /// Feeds one received frame body (`[seq][timestamp_ms][payload]`)
    /// through the connection's reorder buffer to the media pipeline.
    async fn deliver_video_frame(
        &self,
        peer_id: &str,
        mut body: Vec<u8>,
        video_state: &StdMutex<VideoReceiveState>,
        last_activity_ms: &AtomicU64,
    ) {
        let Some((seq, timestamp_ms, payload)) = decode_video_frame(&body) else {
            return;
        };
        mark_active(last_activity_ms);
        let is_keyframe = is_keyframe(payload);
        body.drain(..VIDEO_FRAME_HEADER_LEN);
        let frame = ReceivedVideoFrame {
            seq,
            timestamp_ms,
            is_keyframe,
            payload: body,
        };
        let now = std::time::Instant::now();
        let (ready, request_keyframe) = {
            let mut state = video_state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let out = state.reorder.push(frame, now);
            let request = out.need_keyframe
                && state
                    .last_keyframe_request
                    .is_none_or(|at| now.duration_since(at) >= RECEIVER_KEYFRAME_REQUEST_INTERVAL);
            if request {
                state.last_keyframe_request = Some(now);
            }
            (out.ready, request)
        };
        for frame in ready {
            crate::media_stats::bump(&crate::media_stats::STATS.video_rx);
            let _ = self.video_media_tx.send(VideoPacket {
                peer_id: peer_id.to_string(),
                timestamp_ms: frame.timestamp_ms,
                payload: frame.payload,
            });
        }
        if request_keyframe {
            let _ = self
                .send_control(
                    peer_id,
                    &ControlAction::KeyframeRequest {
                        layer: VideoLayerRequest::High,
                    },
                )
                .await;
        }
    }

    /// Reads one peer-opened chat, control or DM stream until it ends.
    /// Returns `true` if it ended with a read error (reset by the peer, or the
    /// connection was lost) rather than a graceful finish.
    async fn handle_bi_stream(
        &self,
        stream_type: u8,
        peer_id: &str,
        mut recv: RecvStream,
        last_activity_ms: &AtomicU64,
    ) -> bool {
        let mut failed = false;
        let max_frame_len = match stream_type {
            STREAM_CHAT => MAX_CHAT_FRAME_BYTES,
            STREAM_DM => MAX_DM_FRAME_BYTES,
            _ => MAX_CONTROL_FRAME_BYTES,
        };

        loop {
            match crate::messages::read_framed(&mut recv, max_frame_len).await {
                Ok(Some(data)) => match stream_type {
                    STREAM_CHAT => {
                        mark_active(last_activity_ms);
                        if let Ok(message) = String::from_utf8(data) {
                            self.event_tx.send(Event::ChatReceived {
                                peer_id: peer_id.to_string(),
                                message,
                            });
                        }
                    }
                    STREAM_CONTROL => {
                        mark_active(last_activity_ms);
                        if let Ok(action) = serde_json::from_slice::<ControlAction>(&data) {
                            if let ControlAction::Capabilities { gop_video, .. } = action {
                                if gop_video {
                                    self.enable_peer_gop_video(peer_id).await;
                                }
                                continue;
                            }
                            if matches!(
                                action,
                                ControlAction::Heartbeat | ControlAction::CallAuth { .. }
                            ) {
                                continue;
                            }
                            self.event_tx.send(Event::ControlReceived {
                                peer_id: peer_id.to_string(),
                                action,
                            });
                        }
                    }
                    // DM riding a call connection goes through the exact same
                    // dispatch (call-signal/ack/dedup handling) as the
                    // dedicated DM connection reader.
                    STREAM_DM => {
                        handle_dm_frame_payload(self, &data, peer_id).await;
                    }
                    _ => tracing::warn!("Unknown bi stream type: {stream_type}"),
                },
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!("Error reading bi stream from {peer_id}: {e}");
                    failed = true;
                    break;
                }
            }
        }

        failed
    }

    fn send_audio_datagram(
        conn: &Connection,
        sequence: u16,
        data: &[u8],
        timestamp: u64,
    ) -> Result<()> {
        let payload = AudioDatagram::encode(sequence, timestamp, data);
        if let Some(max_size) = conn.max_datagram_size() {
            if payload.len() > max_size {
                tracing::warn!(
                    "Audio datagram too large for peer {} > {}",
                    payload.len(),
                    max_size
                );
                return Ok(());
            }
        }
        conn.send_datagram(Bytes::from(payload))?;
        Ok(())
    }

    pub async fn send_audio_to_all(&self, data: &[u8], timestamp: u64) {
        let peers: Vec<(String, Connection, Arc<AtomicU16>)> = {
            let peers = self.peers.lock().await;
            peers
                .iter()
                // A Reconnecting peer's connection is dead; sending would only
                // fail (and used to log a warning every 20 ms).
                .filter(|(_, peer)| peer.connection_status != PeerConnectionKind::Reconnecting)
                .map(|(peer_id, peer)| {
                    (
                        peer_id.clone(),
                        peer.connection.clone(),
                        peer.audio_sequence.clone(),
                    )
                })
                .collect()
        };
        for (peer_id, conn, seq) in peers {
            // fetch_add wraps on overflow, matching the receiver's
            // wrapping-aware sequence tracking.
            let sequence = seq.fetch_add(1, Ordering::Relaxed);
            match Self::send_audio_datagram(&conn, sequence, data, timestamp) {
                Ok(()) => crate::media_stats::bump(&crate::media_stats::STATS.audio_tx),
                Err(e) => {
                    crate::media_stats::bump(&crate::media_stats::STATS.audio_tx_err);
                    tracing::debug!("Audio datagram send failed for {peer_id}: {e}");
                }
            }
        }
    }

    /// Sends one encoded frame of `layer` to every reachable peer whose
    /// effective layer it is. Peers getting no video at all are marked so
    /// that their next frame is a keyframe; peers on the other layer are
    /// untouched.
    pub async fn send_video_frame_layer(&self, layer: VideoLayer, data: Bytes, timestamp: u64) {
        let oversized = data.len() > MAX_VIDEO_FRAME_BYTES;
        if oversized {
            // Receivers refuse it anyway; treat it as lost so this layer's
            // peers wait for (and we produce) the next keyframe.
            tracing::warn!("Dropping oversized video frame ({} bytes)", data.len());
        }
        let keyframe = is_keyframe(&data);
        let targets: Vec<PeerVideoWriter> = {
            let peers = self.peers.lock().await;
            let mut targets = Vec::with_capacity(peers.len());
            for peer in peers.values() {
                let peer_layer = peer.layer();
                if !peer.is_reachable() || peer_layer.is_none() {
                    peer.video_writer.mark_gap();
                } else if peer_layer == Some(layer) {
                    if oversized {
                        peer.video_writer.mark_gap();
                        peer.pending_keyframe.store(true, Ordering::Relaxed);
                    } else {
                        if keyframe {
                            peer.pending_keyframe.store(false, Ordering::Relaxed);
                        }
                        targets.push(peer.video_writer.clone());
                    }
                }
            }
            targets
        };
        if targets.is_empty() {
            crate::media_stats::bump(&crate::media_stats::STATS.video_tx_no_target);
            return;
        }
        crate::media_stats::bump(&crate::media_stats::STATS.video_tx);
        let now = std::time::Instant::now();
        if keyframe {
            self.lock_keyframe_gate().keyframe_sent(layer, now);
        }
        let frame = PendingVideoFrame {
            timestamp_ms: timestamp,
            payload: data,
            is_keyframe: keyframe,
            queued_at: now,
        };
        for writer in targets {
            writer.enqueue(frame.clone());
        }
    }

    fn lock_keyframe_gate(&self) -> std::sync::MutexGuard<'_, KeyframeGate> {
        self.keyframe_gate
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Which layers the local encoders must produce and which need an IDR
    /// now (at most one per layer per `GLOBAL_KEYFRAME_COOLDOWN`). `None`
    /// when nothing changed since the last report, unless `force_report`.
    pub async fn take_layer_demand(&self, force_report: bool) -> Option<LayerDemand> {
        let peers = self.peers.lock().await;
        let mut gate = self.lock_keyframe_gate();
        let mut need = [false; 2];
        for peer in peers.values().filter(|peer| peer.is_reachable()) {
            let Some(layer) = peer.layer() else {
                continue;
            };
            need[layer as usize] = true;
            if peer.pending_keyframe.swap(false, Ordering::Relaxed) {
                gate.request(layer);
            }
        }
        gate.poll(need, force_report, std::time::Instant::now())
    }

    /// Applies this tick's per-peer congestion levels (re-deriving every
    /// peer's layer) and returns the level for the High encoder.
    pub async fn apply_congestion_levels(&self, levels: &HashMap<String, u8>) -> u8 {
        let peers = self.peers.lock().await;
        let layers: Vec<(Option<VideoLayer>, u8)> = peers
            .iter()
            .map(|(peer_id, peer)| {
                let level = levels.get(peer_id).copied().unwrap_or(0);
                peer.congestion_level.store(level, Ordering::Relaxed);
                (peer.refresh_layer(), level)
            })
            .collect();
        quality::encoder_level(&layers)
    }

    async fn enable_peer_gop_video(&self, peer_id: &str) {
        if let Some(peer) = self.peers.lock().await.get(peer_id) {
            peer.video_writer.enable_gop_video();
        }
    }

    /// Video frames each peer's writer skipped or abandoned since last call.
    pub async fn take_dropped_video_frames(&self) -> HashMap<String, u32> {
        let peers = self.peers.lock().await;
        peers
            .iter()
            .map(|(id, peer)| (id.clone(), peer.video_writer.take_dropped_frames()))
            .collect()
    }

    pub async fn peer_ids(&self) -> Vec<String> {
        self.peers.lock().await.keys().cloned().collect()
    }

    pub async fn has_peers(&self) -> bool {
        !self.peers.lock().await.is_empty()
    }

    pub async fn set_peer_video_layer(&self, peer_id: &str, layer: VideoLayerRequest) {
        if let Some(peer) = self.peers.lock().await.get(peer_id) {
            peer.requested_video_layer
                .store(layer.to_u8(), Ordering::Relaxed);
            peer.refresh_layer();
        }
    }

    /// Ask every connected peer to send a keyframe — used when the local video
    /// pipeline dropped frames (broadcast lag) and may have lost an IDR.
    pub async fn request_keyframes_from_all_peers(&self) {
        let peer_ids: Vec<String> = {
            let peers = self.peers.lock().await;
            peers.keys().cloned().collect()
        };
        self.send_control_to_many(
            &peer_ids,
            &ControlAction::KeyframeRequest {
                layer: VideoLayerRequest::High,
            },
        )
        .await;
    }

    /// Handles a peer's `KeyframeRequest`. Honored at most once per
    /// `KEYFRAME_REQUEST_MIN_INTERVAL_MS` per peer — keyframes are several
    /// times the size of a delta, so an unthrottled peer could inflate our
    /// upload at will. Returns whether a keyframe was scheduled.
    pub async fn request_peer_keyframe(&self, peer_id: &str, layer: VideoLayerRequest) -> bool {
        if layer.to_u8() >= 2 {
            return false;
        }
        let now = Self::current_timestamp_ms();
        let peers = self.peers.lock().await;
        let Some(peer) = peers.get(peer_id) else {
            return false;
        };
        let last = peer.last_keyframe_request_ms.load(Ordering::Relaxed);
        if last != 0 && now.saturating_sub(last) < KEYFRAME_REQUEST_MIN_INTERVAL_MS {
            return false;
        }
        peer.last_keyframe_request_ms.store(now, Ordering::Relaxed);
        peer.pending_keyframe.store(true, Ordering::Relaxed);
        true
    }

    pub async fn send_chat(&self, peer_id: &str, message: &str) -> Result<()> {
        let stream = {
            let peers = self.peers.lock().await;
            peers
                .get(peer_id)
                .map(|p| (p.chat_send.clone(), p.connection.clone()))
        };
        let Some((s, connection)) = stream else {
            anyhow::bail!("Peer {peer_id} is not connected");
        };

        write_call_frame(
            peer_id,
            &s,
            &connection,
            message.as_bytes(),
            CallStream::Chat,
        )
        .await
        .map_err(|e| anyhow::anyhow!("chat to {peer_id} failed: {e}"))
    }

    pub async fn send_chat_to_all(&self, message: &str) -> Vec<String> {
        type ChatTarget = (String, Arc<Mutex<Option<SendStream>>>, Connection);
        let streams: Vec<ChatTarget> = {
            let peers = self.peers.lock().await;
            peers
                .iter()
                .map(|(peer_id, peer)| {
                    (
                        peer_id.clone(),
                        peer.chat_send.clone(),
                        peer.connection.clone(),
                    )
                })
                .collect()
        };

        // Concurrently: a stalled peer must not delay everyone else's chat.
        let results = futures_util::future::join_all(streams.iter().map(
            |(peer_id, stream, connection)| async move {
                write_call_frame(peer_id, stream, connection, message.as_bytes(), CallStream::Chat)
                    .await
                    .map_err(|e| {
                        tracing::debug!("Chat to {peer_id} failed: {e}");
                        peer_id.clone()
                    })
            },
        ))
        .await;
        results.into_iter().filter_map(|r| r.err()).collect()
    }

    pub async fn send_heartbeat_to_all(&self) {
        let peer_ids: Vec<String> = {
            let peers = self.peers.lock().await;
            peers.keys().cloned().collect()
        };

        // Concurrently: one peer with a stalled control stream must not hold
        // up everyone else's heartbeat (and the liveness pass after it).
        futures_util::future::join_all(
            peer_ids
                .iter()
                .map(|peer_id| self.send_control(peer_id, &ControlAction::Heartbeat)),
        )
        .await;
    }

    async fn latest_reconnect_ticket(&self, peer_id: &str, now: u64) -> Option<String> {
        self.latest_reconnect_ticket_within(peer_id, now, RECONNECT_RETRY_AFTER_MS)
            .await
    }

    async fn latest_reconnect_ticket_within(
        &self,
        peer_id: &str,
        now: u64,
        retry_after_ms: u64,
    ) -> Option<String> {
        let tickets = self.peer_tickets.lock().await;
        let record = tickets.get(peer_id)?;
        if record
            .last_dial_failed_ms
            .is_some_and(|failed_at| now.saturating_sub(failed_at) < retry_after_ms)
        {
            return None;
        }
        Some(record.ticket.clone())
    }

    async fn spawn_peer_reconnect(&self, peer_id: String, ticket: String) {
        let Some(endpoint) = self.endpoint.get().cloned() else {
            return;
        };
        let Some(reservation) = self.reserve_call_connecting_guard(&peer_id) else {
            return;
        };
        if let Some(peer) = self.peers.lock().await.get(&peer_id) {
            peer.reconnect_attempted_ms
                .store(Self::current_timestamp_ms(), Ordering::Relaxed);
        }

        let manager = self.clone();
        tokio::spawn(async move {
            let _reservation = reservation;
            let endpoint_ticket = match crate::node::parse_external_ticket(&ticket) {
                Ok(endpoint_ticket) => endpoint_ticket,
                Err(e) => {
                    tracing::warn!("Reconnect: invalid ticket for {peer_id}: {e}");
                    manager.record_peer_ticket_dial_failure(&peer_id).await;
                    return;
                }
            };

            let addr = endpoint_ticket.endpoint_addr().clone();
            if addr.id.to_string() != peer_id {
                tracing::warn!("Reconnect: ticket node id did not match peer {peer_id}");
                manager.record_peer_ticket_dial_failure(&peer_id).await;
                return;
            }

            match dial_peer_with_timeout(
                &endpoint,
                addr,
                crate::node::NAFAQ_ALPN,
                CALL_DIAL_TIMEOUT,
                "timed out reconnecting peer",
            )
            .await
            {
                Ok(connection) => {
                    // The call may have ended (user hung up, or the liveness
                    // ladder's own final timeout already gave up) while this
                    // redial was in flight. Check the peer is still expected
                    // before reviving it, so a straggler reconnect can't
                    // resurrect a call that was intentionally torn down.
                    if !manager.peers.lock().await.contains_key(&peer_id) {
                        connection.close(0u32.into(), CLOSE_RECONNECT_NO_LONGER_WANTED);
                        return;
                    }
                    if let Err(e) = manager.setup_outgoing_connection(connection).await {
                        tracing::warn!("Reconnect: failed to set up peer {peer_id}: {e}");
                        manager.record_peer_ticket_dial_failure(&peer_id).await;
                    }
                }
                Err(e) => {
                    tracing::warn!("Reconnect: failed to dial peer {peer_id}: {e}");
                    manager.record_peer_ticket_dial_failure(&peer_id).await;
                }
            }
        });
    }

    /// Move a peer straight to `Reconnecting` and kick off a redial when its
    /// connection ends via a silent QUIC idle-timeout — the transport gives up
    /// (`max_idle_timeout`, node.rs) well before the liveness ladder's own
    /// Suspect→Reconnecting promotion would (`SUSPECT_AFTER_MS`/
    /// `RECONNECT_AFTER_MS` above), so without this the peer is evicted before
    /// a reconnect is ever attempted. Returns `false` (doing nothing) if the
    /// connection was already superseded/evicted, or no ticket is cached to
    /// redial with — callers fall back to the normal teardown in that case.
    /// The liveness loop's `DISCONNECT_AFTER_MS` bound still applies from
    /// here: it sees the same `Reconnecting` status and unchanged
    /// `last_activity_ms`, and keeps retrying (or finally gives up) exactly as
    /// it does for a liveness-ladder-detected drop.
    async fn try_begin_peer_reconnect(&self, peer_id: &str, expected_connection_id: usize) -> bool {
        let now = Self::current_timestamp_ms();
        let Some(ticket) = self.latest_reconnect_ticket(peer_id, now).await else {
            return false;
        };

        let became_reconnecting = {
            let mut peers = self.peers.lock().await;
            match peers.get_mut(peer_id) {
                Some(peer) if peer.connection.stable_id() == expected_connection_id => {
                    peer.connection_status = PeerConnectionKind::Reconnecting;
                    true
                }
                _ => false,
            }
        };
        if !became_reconnecting {
            return false;
        }

        self.emit_peer_connection_status(
            peer_id,
            PeerConnectionKind::Reconnecting,
            Some("connection dropped; attempting reconnect".to_string()),
        );
        self.spawn_peer_reconnect(peer_id.to_string(), ticket).await;
        true
    }

    pub async fn maintain_peer_liveness(&self) {
        let now = Self::current_timestamp_ms();
        let mut suspect_peer_ids = Vec::new();
        let mut suspect_reconnect_peer_ids = Vec::new();
        let mut reconnect_peer_ids = Vec::new();
        let mut closed_reconnect_peer_ids = Vec::new();
        let mut connected_peer_ids = Vec::new();
        let mut disconnected_peer_ids = Vec::new();

        {
            let mut peers = self.peers.lock().await;
            for (peer_id, peer) in peers.iter_mut() {
                let idle_ms = now.saturating_sub(peer.last_activity_ms.load(Ordering::Relaxed));
                // Recent activity on a connection that has since closed says
                // nothing about the peer being reachable now.
                let closed = peer.connection.close_reason().is_some();
                if idle_ms > DISCONNECT_AFTER_MS {
                    disconnected_peer_ids.push(peer_id.clone());
                } else {
                    match peer.connection_status {
                        PeerConnectionKind::Connected if idle_ms > SUSPECT_AFTER_MS => {
                            peer.connection_status = PeerConnectionKind::Suspect;
                            suspect_peer_ids.push(peer_id.clone());
                        }
                        PeerConnectionKind::Suspect if idle_ms > RECONNECT_AFTER_MS => {
                            suspect_reconnect_peer_ids.push(peer_id.clone());
                        }
                        PeerConnectionKind::Reconnecting if idle_ms > RECONNECT_AFTER_MS => {
                            reconnect_peer_ids.push(peer_id.clone());
                        }
                        // The connection is already gone: don't sit out the
                        // full RECONNECT_AFTER_MS silence, retry after a short
                        // backoff since the last attempt.
                        PeerConnectionKind::Reconnecting
                            if closed
                                && now.saturating_sub(
                                    peer.reconnect_attempted_ms.load(Ordering::Relaxed),
                                ) >= CLOSED_RECONNECT_RETRY_AFTER_MS =>
                        {
                            closed_reconnect_peer_ids.push(peer_id.clone());
                        }
                        _ if idle_ms <= SUSPECT_AFTER_MS
                            && !closed
                            && peer.connection_status != PeerConnectionKind::Connected =>
                        {
                            peer.connection_status = PeerConnectionKind::Connected;
                            connected_peer_ids.push(peer_id.clone());
                        }
                        _ => {}
                    }
                }
            }
        }

        for peer_id in suspect_peer_ids {
            tracing::info!("Marking peer {peer_id} suspect after liveness timeout");
            self.emit_peer_connection_status(
                &peer_id,
                PeerConnectionKind::Suspect,
                Some("peer liveness is stale".to_string()),
            );
        }

        for peer_id in connected_peer_ids {
            self.emit_peer_connection_status(&peer_id, PeerConnectionKind::Connected, None);
        }

        for peer_id in suspect_reconnect_peer_ids {
            let Some(ticket) = self.latest_reconnect_ticket(&peer_id, now).await else {
                self.emit_peer_connection_status(
                    &peer_id,
                    PeerConnectionKind::Suspect,
                    Some(
                        "peer liveness is stale; waiting for fresh peer ticket or activity"
                            .to_string(),
                    ),
                );
                continue;
            };

            let mut should_reconnect = false;
            {
                let mut peers = self.peers.lock().await;
                if let Some(peer) = peers.get_mut(&peer_id) {
                    let idle_ms = now.saturating_sub(peer.last_activity_ms.load(Ordering::Relaxed));
                    if peer.connection_status == PeerConnectionKind::Suspect
                        && idle_ms > RECONNECT_AFTER_MS
                        && idle_ms <= DISCONNECT_AFTER_MS
                    {
                        peer.connection_status = PeerConnectionKind::Reconnecting;
                        should_reconnect = true;
                    }
                }
            }

            if should_reconnect {
                self.emit_peer_connection_status(
                    &peer_id,
                    PeerConnectionKind::Reconnecting,
                    Some("peer liveness is stale; attempting reconnect".to_string()),
                );
                self.spawn_peer_reconnect(peer_id, ticket).await;
            }
        }

        for peer_id in reconnect_peer_ids {
            if let Some(ticket) = self.latest_reconnect_ticket(&peer_id, now).await {
                self.spawn_peer_reconnect(peer_id, ticket).await;
            }
        }

        for peer_id in closed_reconnect_peer_ids {
            if let Some(ticket) = self
                .latest_reconnect_ticket_within(&peer_id, now, CLOSED_RECONNECT_RETRY_AFTER_MS)
                .await
            {
                self.spawn_peer_reconnect(peer_id, ticket).await;
            }
        }

        for peer_id in disconnected_peer_ids {
            tracing::info!("Disconnecting stale peer {peer_id} after liveness timeout");
            // Reconnect attempts exhausted: forget the ticket.
            self.cleanup_peer(
                &peer_id,
                PeerCleanup {
                    close_reason: Some(CLOSE_PEER_TIMEOUT),
                    ..Default::default()
                },
            )
            .await;
        }
    }

    pub async fn send_control(&self, peer_id: &str, action: &ControlAction) -> Result<()> {
        let data = serde_json::to_vec(action)?;
        let stream = {
            let peers = self.peers.lock().await;
            peers
                .get(peer_id)
                .map(|p| (p.control_send.clone(), p.connection.clone()))
        };
        let Some((s, connection)) = stream else {
            anyhow::bail!("Peer {peer_id} is not connected");
        };

        // A peer that stopped reading would otherwise block this forever
        // (and every caller queued behind the stream lock).
        write_call_frame(peer_id, &s, &connection, &data, CallStream::Control)
            .await
            .map_err(|e| anyhow::anyhow!("control write to {peer_id} failed: {e}"))
    }

    fn inspect_selected_path(connection: &Connection) -> SelectedPathSnapshot {
        let paths = connection.paths();
        let selected = paths
            .iter()
            .find(|path| path.is_selected())
            .or_else(|| paths.iter().next());
        match selected {
            Some(path) => {
                let stats = path.stats();
                SelectedPathSnapshot {
                    is_direct: path.remote_addr().is_ip(),
                    rtt_ms: Some(stats.rtt.as_millis() as u64),
                    lost_packets: stats.lost_packets,
                    lost_bytes: stats.lost_bytes,
                    path_key: Some(format!("{:?}|{:?}", path.id(), path.remote_addr())),
                }
            }
            None => SelectedPathSnapshot {
                is_direct: false,
                rtt_ms: connection.rtt(PathId::ZERO).map(|rtt| rtt.as_millis() as u64),
                lost_packets: 0,
                lost_bytes: 0,
                path_key: None,
            },
        }
    }

    pub async fn snapshot_network_stats(&self) -> Vec<NetworkPeerStats> {
        let peers = self.peers.lock().await;

        peers
            .iter()
            .map(|(peer_id, peer)| {
                let snap = Self::inspect_selected_path(&peer.connection);
                NetworkPeerStats {
                    peer_id: peer_id.clone(),
                    rtt_ms: snap.rtt_ms.unwrap_or_default(),
                    lost_packets: snap.lost_packets,
                    lost_bytes: snap.lost_bytes,
                    datagram_send_buffer_space: peer.connection.datagram_send_buffer_space(),
                    path_key: snap.path_key,
                }
            })
            .collect()
    }

    fn inspect_connection_path(
        connection: &Connection,
        peer_id: String,
        scope: &'static str,
    ) -> PeerConnectionPath {
        let snap = Self::inspect_selected_path(connection);
        PeerConnectionPath {
            peer_id,
            transport: if snap.is_direct { "direct" } else { "relay" }.to_string(),
            rtt_ms: snap.rtt_ms,
            scope: Some(scope.to_string()),
        }
    }

    /// Returns every peer that currently has a live (not closed) DM connection.
    pub async fn connected_dm_peer_ids(&self) -> Vec<String> {
        let dm_peers = self.dm_peers.lock().await;
        dm_peers
            .iter()
            .filter(|(_, peer)| peer.connection.close_reason().is_none())
            .map(|(peer_id, _)| peer_id.clone())
            .collect()
    }

    /// Returns whether the live connection to `peer_id` (preferring an active
    /// call connection, otherwise the DM connection) is direct UDP or relayed.
    pub async fn peer_connection_path(&self, peer_id: &str) -> PeerConnectionPath {
        {
            let peers = self.peers.lock().await;
            if let Some(peer) = peers.get(peer_id) {
                if peer.connection.close_reason().is_none() {
                    return Self::inspect_connection_path(
                        &peer.connection,
                        peer_id.to_string(),
                        "call",
                    );
                }
            }
        }
        {
            let dm_peers = self.dm_peers.lock().await;
            if let Some(peer) = dm_peers.get(peer_id) {
                if peer.connection.close_reason().is_none() {
                    return Self::inspect_connection_path(
                        &peer.connection,
                        peer_id.to_string(),
                        "dm",
                    );
                }
            }
        }
        PeerConnectionPath {
            peer_id: peer_id.to_string(),
            transport: "none".to_string(),
            rtt_ms: None,
            scope: None,
        }
    }

    /// Returns the live path (`direct` vs `relay` + RTT) for every peer in the
    /// current call.
    pub async fn call_peer_connection_paths(&self) -> Vec<PeerConnectionPath> {
        let peers = self.peers.lock().await;
        peers
            .iter()
            .filter(|(_, peer)| peer.connection.close_reason().is_none())
            .map(|(peer_id, peer)| {
                Self::inspect_connection_path(&peer.connection, peer_id.clone(), "call")
            })
            .collect()
    }

    // ── DM connection management ────────────────────────────────────────

    /// Drops `peer_id`'s DM path (closing a dedicated connection), e.g. when
    /// the contact is blocked.
    pub async fn drop_dm_peer(&self, peer_id: &str, reason: &'static [u8]) {
        self.cleanup_dm(peer_id, Some(reason), None).await;
    }

    pub async fn disconnect_peer(&self, peer_id: &str) -> Result<()> {
        // User ended the call: forget the ticket.
        self.cleanup_peer(
            peer_id,
            PeerCleanup {
                close_reason: Some(CLOSE_CALL_ENDED),
                ..Default::default()
            },
        )
        .await;
        // This is the explicit, user-initiated hang-up path (the `end_call`
        // command, invoked per-peer by the frontend's terminateCall). Once
        // the last peer is gone, the call is genuinely over from our side —
        // stop accepting new inbound dials for the outstanding ticket.
        //
        // Deliberately NOT done in the automatic liveness/reconnect-timeout
        // disconnect paths: those exist specifically so a transient network
        // drop can self-heal via redial (including the other side racing us
        // with its own inbound reconnect), and clearing the flag there could
        // reject a legitimate in-flight reconnect.
        if self.peer_count().await == 0 {
            self.set_active_call(None);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;
    use std::time::Duration;

    use iroh::{endpoint::Connection, protocol::Router, EndpointAddr, SecretKey, TransportAddr};
    use iroh_tickets::{endpoint::EndpointTicket, Ticket};
    use tokio::time::timeout;

    use crate::node;
    use crate::protocol::{NafaqDmProtocol, NafaqProtocol};

    fn test_manager(
        event_tx: broadcast::Sender<Event>,
        audio_tx: broadcast::Sender<AudioPacket>,
        video_tx: broadcast::Sender<VideoPacket>,
    ) -> ConnectionManager {
        // Tests observe the UI broadcast; the internal side is unused here.
        let (bus, _internal) = EventBus::with_ui(event_tx);
        ConnectionManager::new(
            bus,
            audio_tx,
            video_tx,
            Arc::new(Mutex::new(None)),
            Storage::open_in_memory().unwrap(),
        )
    }

    fn trust(mgr: &ConnectionManager, peer_id: &str) {
        mgr.storage()
            .upsert_contact(&crate::messages::Contact {
                node_id: peer_id.to_string(),
                display_name: "peer".into(),
                added_at: 0,
                last_seen: 0,
                source: crate::messages::ContactSource::Manual,
                blocked: false,
                relay_url: None,
                relay_updated_at: None,
            })
            .unwrap();
    }

    #[tokio::test]
    async fn relay_update_is_only_accepted_from_trusted_contacts() {
        let (event_tx, mut events) = broadcast::channel::<Event>(64);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let mgr = test_manager(event_tx, audio_tx, video_tx);
        let frame = |url: &str| {
            serde_json::to_vec(&DmMessage::RelayUpdate { relay_url: url.into() }).unwrap()
        };
        // IP literals keep the public-host check DNS-free.
        let custom = "https://8.8.8.8/";

        let stranger = SecretKey::generate().public().to_string();
        handle_dm_frame_payload(&mgr, &frame(custom), &stranger).await;
        assert_eq!(mgr.storage().contact_relay_url(&stranger).unwrap(), None);
        assert_eq!(mgr.storage().get_contact_trust(&stranger).unwrap(), None, "no contact row created");

        let blocked = SecretKey::generate().public().to_string();
        mgr.storage().set_contact_blocked(&blocked, true).unwrap();
        handle_dm_frame_payload(&mgr, &frame(custom), &blocked).await;
        assert_eq!(mgr.storage().contact_relay_url(&blocked).unwrap(), None);

        let friend = SecretKey::generate().public().to_string();
        trust(&mgr, &friend);
        handle_dm_frame_payload(&mgr, &frame("https://127.0.0.1"), &friend).await;
        assert_eq!(mgr.storage().contact_relay_url(&friend).unwrap(), None, "SSRF guard");

        handle_dm_frame_payload(&mgr, &frame(custom), &friend).await;
        assert_eq!(
            mgr.storage().contact_relay_url(&friend).unwrap().as_deref(),
            Some("https://8.8.8.8")
        );
        let event = crate::test_support::wait_for_event(&mut events, Duration::from_secs(1), |e| {
            matches!(e, Event::ContactRelayUpdated { .. })
        })
        .await;
        assert!(matches!(
            event,
            Some(Event::ContactRelayUpdated { peer_id, relay_url: Some(url), .. })
                if peer_id == friend && url == "https://8.8.8.8"
        ));

        handle_dm_frame_payload(&mgr, &frame(node::RELAY_URL), &friend).await;
        assert_eq!(mgr.storage().contact_relay_url(&friend).unwrap(), None, "back on the default relay");
    }

    /// Simulates a DM write timeout: the send stream is taken out of its
    /// slot (and the attached flag cleared, as the real reset path does).
    async fn take_dm_send_stream(mgr: &ConnectionManager, peer_id: &str) -> usize {
        let (slot, attached, id) = {
            let dm_peers = mgr.dm_peers.lock().await;
            let entry = dm_peers.get(peer_id).expect("DM peer should be connected");
            (
                entry.dm_send.clone(),
                entry.dm_send_attached.clone(),
                entry.connection.stable_id(),
            )
        };
        attached.store(false, Ordering::Release);
        *slot.lock().await = None;
        id
    }

    fn test_public_key() -> iroh::PublicKey {
        SecretKey::generate().public()
    }

    fn serialize_endpoint_addr(addr: EndpointAddr) -> String {
        EndpointTicket::new(addr).encode_string()
    }

    async fn wait_for_relay_addr(endpoint: &iroh::Endpoint) -> EndpointAddr {
        timeout(Duration::from_secs(60), async {
            loop {
                let mut addr = endpoint.addr();
                addr.addrs
                    .retain(|transport_addr| transport_addr.is_relay());
                if !addr.addrs.is_empty() {
                    return addr;
                }
                let _ = tokio::time::timeout(Duration::from_millis(250), endpoint.online()).await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("endpoint did not publish a relay address")
    }

    async fn set_peer_liveness(
        manager: &ConnectionManager,
        peer_id: &str,
        idle_ms: u64,
        status: PeerConnectionKind,
    ) {
        let mut peers = manager.peers.lock().await;
        let peer = peers.get_mut(peer_id).expect("test peer should exist");
        peer.last_activity_ms.store(
            ConnectionManager::current_timestamp_ms().saturating_sub(idle_ms),
            Ordering::Relaxed,
        );
        peer.connection_status = status;
    }

    async fn connected_call_pair(
        event_tx_a: broadcast::Sender<Event>,
        event_tx_b: broadcast::Sender<Event>,
    ) -> (
        Arc<ConnectionManager>,
        ConnectionManager,
        iroh::Endpoint,
        iroh::Endpoint,
        Router,
        String,
    ) {
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a, audio_tx_a, video_tx_a));

        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b, audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_ALPN, NafaqProtocol::new(mgr_a.clone()))
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();

        // Mirrors production's create_call/join_call, which mark a call
        // session active before anyone can dial in (or out) — without this,
        // the protocol-level ghost-call gate (setup_connection) rejects the
        // test connection below on both sides.
        mgr_a.set_call_session_active(true);
        mgr_b.set_call_session_active(true);

        let addr_a = node::parse_ticket(&node::generate_ticket(&endpoint_a))
            .unwrap()
            .endpoint_addr()
            .clone();
        let peer_id = mgr_b.connect_to_peer(&endpoint_b, addr_a).await.unwrap();
        // A registers the inbound side asynchronously (router accept); wait
        // for it so tests that immediately act on the connection don't race
        // A's setup.
        let b_id = endpoint_b.id().to_string();
        timeout(Duration::from_secs(10), async {
            while !mgr_a.call_peer_connected(&b_id).await {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("A should register B's inbound call connection");

        (mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, peer_id)
    }

    #[test]
    fn call_connection_accepts_one_bi_stream_per_type() {
        let mut seen = HashSet::new();
        assert!(accept_call_bi_stream_type(&mut seen, STREAM_CHAT));
        assert!(accept_call_bi_stream_type(&mut seen, STREAM_CONTROL));
        assert!(accept_call_bi_stream_type(&mut seen, STREAM_DM));
        assert!(!accept_call_bi_stream_type(&mut seen, STREAM_CHAT));
        assert!(!accept_call_bi_stream_type(&mut seen, STREAM_CONTROL));
        assert!(!accept_call_bi_stream_type(&mut seen, STREAM_DM));
        assert!(!accept_call_bi_stream_type(
            &mut HashSet::new(),
            STREAM_VIDEO
        ));
        assert!(!accept_call_bi_stream_type(&mut HashSet::new(), 0x7f));
    }

    #[test]
    fn dm_frame_cap_fits_a_maximal_escaped_text() {
        // Worst case: 64 KiB of control chars, each JSON-escaped to \u00XX.
        let text = DmMessage::Text {
            content: "\u{1}".repeat(64 * 1024),
            timestamp: u64::MAX,
            id: Some("x".repeat(64)),
            reply_to_id: None,
            reply_preview: None,
        };
        let encoded = serde_json::to_vec(&text).unwrap();
        assert!(encoded.len() <= MAX_DM_FRAME_BYTES, "{} bytes", encoded.len());
    }

    #[test]
    fn duplicate_tie_break_prefers_outbound_for_higher_local_id() {
        assert_eq!(
            preferred_connection_direction("node-z", "node-a"),
            ConnectionDirection::Outbound
        );
        assert_eq!(
            preferred_connection_direction("node-a", "node-z"),
            ConnectionDirection::Inbound
        );
    }

    #[test]
    fn duplicate_tie_break_is_complementary_for_simultaneous_dials() {
        let low = "node-a";
        let high = "node-z";

        assert!(should_replace_connection(
            low,
            high,
            ConnectionDirection::Outbound,
            ConnectionDirection::Inbound
        ));
        assert!(!should_replace_connection(
            low,
            high,
            ConnectionDirection::Inbound,
            ConnectionDirection::Outbound
        ));
        assert!(should_replace_connection(
            high,
            low,
            ConnectionDirection::Inbound,
            ConnectionDirection::Outbound
        ));
        assert!(!should_replace_connection(
            high,
            low,
            ConnectionDirection::Outbound,
            ConnectionDirection::Inbound
        ));
    }

    #[test]
    fn reconnecting_call_candidate_can_replace_same_direction_connection() {
        assert!(should_accept_call_connection_candidate(
            None,
            "node-z",
            ConnectionDirection::Outbound,
            &PeerConnectionKind::Reconnecting,
            ConnectionDirection::Outbound,
        ));
        assert!(!should_accept_call_connection_candidate(
            None,
            "node-z",
            ConnectionDirection::Outbound,
            &PeerConnectionKind::Connected,
            ConnectionDirection::Outbound,
        ));
    }

    #[tokio::test]
    async fn duplicate_call_reservation_allows_only_one_in_flight_connect() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        assert!(manager.reserve_call_connecting("peer-a").await);
        assert!(!manager.reserve_call_connecting("peer-a").await);
        assert!(manager.reserve_call_connecting("peer-b").await);

        manager.clear_call_connecting("peer-a").await;
        assert!(manager.reserve_call_connecting("peer-a").await);
    }

    #[tokio::test]
    async fn duplicate_dm_reservation_allows_only_one_in_flight_connect() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        assert!(manager.reserve_dm_connecting("peer-a").await);
        assert!(!manager.reserve_dm_connecting("peer-a").await);
        assert!(manager.reserve_dm_connecting("peer-b").await);

        manager.clear_dm_connecting("peer-a").await;
        assert!(manager.reserve_dm_connecting("peer-a").await);
    }

    #[tokio::test]
    async fn call_connection_reservation_guard_cleans_up_on_drop() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        let guard = manager
            .reserve_call_connecting_guard("peer-a")
            .expect("first reservation should succeed");
        assert!(manager.reserve_call_connecting_guard("peer-a").is_none());

        drop(guard);

        assert!(manager.reserve_call_connecting_guard("peer-a").is_some());
    }

    #[tokio::test]
    async fn dm_connection_reservation_guard_cleans_up_on_drop() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        let guard = manager
            .reserve_dm_connecting_guard("peer-a")
            .expect("first reservation should succeed");
        assert!(manager.reserve_dm_connecting_guard("peer-a").is_none());

        drop(guard);

        assert!(manager.reserve_dm_connecting_guard("peer-a").is_some());
    }

    #[tokio::test]
    async fn duplicate_call_connection_attempt_returns_in_progress_error() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);
        let endpoint = node::create_test_endpoint().await.unwrap();
        let addr = endpoint.addr();
        let peer_id = addr.id.to_string();

        assert!(manager.reserve_call_connecting(&peer_id).await);

        let err = manager
            .connect_to_peer_with_timeout(&endpoint, addr, Duration::from_millis(1))
            .await
            .expect_err("duplicate in-flight connect must not report success");
        assert_eq!(
            err.to_string(),
            format!("connection already in progress for peer {peer_id}")
        );

        endpoint.close().await;
    }

    #[tokio::test]
    async fn duplicate_dm_connection_attempt_returns_in_progress_error() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        assert!(manager.reserve_dm_connecting("peer-a").await);

        let err = manager
            .connect_dm("peer-a")
            .await
            .expect_err("duplicate in-flight DM connect must not report success");
        assert_eq!(
            err.to_string(),
            "DM connection already in progress for peer peer-a"
        );
    }

    #[tokio::test]
    async fn resilience_timeout_helper_returns_clear_error() {
        let _net = crate::test_support::network_permit().await;
        let err = with_timeout(
            Duration::from_millis(5),
            "timed out test helper",
            std::future::pending::<Result<()>>(),
        )
        .await
        .expect_err("pending future should time out");

        assert_eq!(err.to_string(), "timed out test helper");
    }

    #[tokio::test]
    async fn timeout_helper_returns_successful_result() {
        let _net = crate::test_support::network_permit().await;
        let value = with_timeout(Duration::from_secs(1), "timed out test helper", async {
            Ok(7usize)
        })
        .await
        .expect("ready future should not time out");

        assert_eq!(value, 7);
    }

    #[tokio::test]
    async fn resilience_ticket_upsert_changed_ticket_updates_record() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        assert!(manager.upsert_peer_ticket("peer-a", "ticket-1").await);
        let first_updated = manager
            .peer_tickets
            .lock()
            .await
            .get("peer-a")
            .expect("ticket record")
            .last_updated_ms;

        manager.record_peer_ticket_dial_failure("peer-a").await;
        assert!(manager.upsert_peer_ticket("peer-a", "ticket-2").await);

        let record = manager
            .peer_tickets
            .lock()
            .await
            .get("peer-a")
            .expect("ticket record")
            .clone();
        assert_eq!(record.ticket, "ticket-2");
        assert!(record.last_updated_ms >= first_updated);
        assert_eq!(record.last_dial_failed_ms, None);
        assert_eq!(record.dial_failures, 0);
    }

    #[tokio::test]
    async fn ticket_upsert_identical_ticket_preserves_failure_counters() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        assert!(manager.upsert_peer_ticket("peer-a", "ticket-1").await);
        manager.record_peer_ticket_dial_failure("peer-a").await;
        manager.record_peer_ticket_dial_failure("peer-a").await;
        let failed_at = manager
            .peer_tickets
            .lock()
            .await
            .get("peer-a")
            .expect("ticket record")
            .last_dial_failed_ms;

        assert!(!manager.upsert_peer_ticket("peer-a", "ticket-1").await);

        let record = manager
            .peer_tickets
            .lock()
            .await
            .get("peer-a")
            .expect("ticket record")
            .clone();
        assert_eq!(record.ticket, "ticket-1");
        assert_eq!(record.last_dial_failed_ms, failed_at);
        assert_eq!(record.dial_failures, 2);
    }

    #[tokio::test]
    async fn private_relay_ticket_is_rejected_before_cache_or_dial() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);
        let private_relay = "https://192.168.1.10".parse().unwrap();
        let addr =
            EndpointAddr::from_parts(test_public_key(), [TransportAddr::Relay(private_relay)]);
        let peer_id = addr.id.to_string();
        let ticket = serialize_endpoint_addr(addr);

        manager
            .handle_peer_announce("sender", peer_id.clone(), ticket.clone())
            .await;
        assert!(
            !manager.peer_tickets.lock().await.contains_key(&peer_id),
            "private relay announce must not be cached"
        );

        let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .bind()
            .await
            .unwrap();
        let err = manager
            .connect_to_peer_with_ticket(&endpoint, &ticket)
            .await
            .expect_err("private relay ticket should be rejected before dialing");
        assert!(err.to_string().contains("unsupported relay"));
        assert!(
            !manager.peer_tickets.lock().await.contains_key(&peer_id),
            "private relay join ticket must not be cached"
        );
        endpoint.close().await;
    }

    #[tokio::test]
    async fn invalid_or_private_relay_ticket_replay_does_not_replace_trusted_cache() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        let trusted_addr = EndpointAddr::from_parts(
            test_public_key(),
            [TransportAddr::Relay(node::RELAY_URL_PARSED.clone())],
        );
        let peer_id = trusted_addr.id.to_string();
        let trusted_ticket = serialize_endpoint_addr(trusted_addr);
        assert!(manager.upsert_peer_ticket(&peer_id, &trusted_ticket).await);

        let private_relay = "https://10.0.0.7".parse().unwrap();
        let foreign_addr = EndpointAddr::from_parts(
            peer_id.parse().unwrap(),
            [TransportAddr::Relay(private_relay)],
        );
        let foreign_ticket = serialize_endpoint_addr(foreign_addr);

        manager
            .handle_peer_announce("sender", peer_id.clone(), foreign_ticket.clone())
            .await;
        manager
            .handle_peer_announce("sender", peer_id.clone(), "not-a-ticket".to_string())
            .await;

        let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .bind()
            .await
            .unwrap();
        let foreign_err = manager
            .connect_to_peer_with_ticket(&endpoint, &foreign_ticket)
            .await
            .expect_err("private relay replay must be rejected");
        assert!(foreign_err.to_string().contains("unsupported relay"));
        manager
            .connect_to_peer_with_ticket(&endpoint, "not-a-ticket")
            .await
            .expect_err("invalid ticket replay must be rejected");

        let cached_ticket = manager
            .peer_tickets
            .lock()
            .await
            .get(&peer_id)
            .expect("trusted ticket should remain cached")
            .ticket
            .clone();
        assert_eq!(cached_ticket, trusted_ticket);
        assert!(!manager.peers.lock().await.contains_key(&peer_id));

        endpoint.close().await;
    }

    #[tokio::test]
    async fn announce_whose_ticket_is_for_another_peer_is_rejected() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        let victim_addr = EndpointAddr::from_parts(
            test_public_key(),
            [TransportAddr::Relay(node::RELAY_URL_PARSED.clone())],
        );
        let victim_id = victim_addr.id.to_string();
        let attacker_addr = EndpointAddr::from_parts(
            test_public_key(),
            [TransportAddr::Relay(node::RELAY_URL_PARSED.clone())],
        );
        let attacker_ticket = serialize_endpoint_addr(attacker_addr);

        manager
            .handle_peer_announce("sender", victim_id.clone(), attacker_ticket)
            .await;
        assert!(manager.peer_tickets.lock().await.is_empty());
    }

    #[tokio::test]
    async fn own_relay_and_direct_only_tickets_are_accepted_for_cache() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        let own_relay_addr = EndpointAddr::from_parts(
            test_public_key(),
            [TransportAddr::Relay(node::RELAY_URL_PARSED.clone())],
        );
        let own_relay_peer_id = own_relay_addr.id.to_string();
        let own_relay_ticket = serialize_endpoint_addr(own_relay_addr);
        manager
            .handle_peer_announce(
                "sender",
                own_relay_peer_id.clone(),
                own_relay_ticket.clone(),
            )
            .await;

        let direct_addr = EndpointAddr::from_parts(
            test_public_key(),
            [TransportAddr::Ip("127.0.0.1:12345".parse().unwrap())],
        );
        let direct_peer_id = direct_addr.id.to_string();
        let direct_ticket = serialize_endpoint_addr(direct_addr);
        manager
            .handle_peer_announce("sender", direct_peer_id.clone(), direct_ticket.clone())
            .await;

        let tickets = manager.peer_tickets.lock().await;
        assert_eq!(
            tickets
                .get(&own_relay_peer_id)
                .map(|record| record.ticket.as_str()),
            Some(own_relay_ticket.as_str())
        );
        assert_eq!(
            tickets
                .get(&direct_peer_id)
                .map(|record| record.ticket.as_str()),
            Some(direct_ticket.as_str())
        );
    }

    #[test]
    fn only_tickets_of_currently_connected_peers_are_announced() {
        let record = |ticket: &str| PeerTicketRecord {
            ticket: ticket.to_string(),
            last_updated_ms: 0,
            last_dial_failed_ms: None,
            dial_failures: 0,
        };
        let tickets = HashMap::from([
            ("in-call".to_string(), record("t-in-call")),
            ("past-call".to_string(), record("t-past-call")),
            ("newcomer".to_string(), record("t-newcomer")),
        ]);
        let connected = HashSet::from(["in-call".to_string(), "newcomer".to_string()]);

        let announced = tickets_to_announce(&tickets, &connected, "newcomer");

        assert_eq!(
            announced,
            vec![("in-call".to_string(), "t-in-call".to_string())]
        );
    }

    #[tokio::test]
    async fn deliberate_disconnect_forgets_ticket_even_without_peer_entry() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        // The close watcher already removed the entry (e.g. the remote hung up
        // first); the user's end_call must still forget the ticket.
        assert!(manager.upsert_peer_ticket("peer-a", "ticket-1").await);
        manager.disconnect_peer("peer-a").await.unwrap();
        assert!(!manager.peer_tickets.lock().await.contains_key("peer-a"));
    }

    #[tokio::test]
    async fn connection_scoped_cleanup_without_entry_keeps_ticket() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        // A stale connection's watcher that finds no matching entry must not
        // touch the ticket owned by whatever replaced it.
        assert!(manager.upsert_peer_ticket("peer-a", "ticket-1").await);
        let removed = manager
            .cleanup_peer(
                "peer-a",
                PeerCleanup {
                    connection_id: Some(12345),
                    ..Default::default()
                },
            )
            .await;
        assert!(!removed);
        assert!(manager.peer_tickets.lock().await.contains_key("peer-a"));
    }

    #[test]
    fn relay_target_selection_is_independent_of_auto_dial_outcome() {
        let peers = [
            "sender".to_string(),
            "relay-target".to_string(),
            "announced".to_string(),
        ];

        let relay_targets = relay_targets_for_announce(peers.iter(), "sender", "announced");

        assert_eq!(relay_targets, vec!["relay-target".to_string()]);
    }

    #[tokio::test]
    async fn resilience_missing_ticket_or_endpoint_is_not_announced() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);

        assert!(manager.latest_self_announce_action().await.is_none());

        *manager.latest_ticket.lock().await = Some("ticket-before-endpoint-ready".to_string());
        assert!(manager.latest_self_announce_action().await.is_none());
    }

    #[tokio::test]
    async fn resilience_ticket_latest_self_announce_uses_latest_ticket_only() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(8);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let manager = test_manager(event_tx, audio_tx, video_tx);
        let endpoint = node::create_test_endpoint().await.unwrap();
        let own_id = endpoint.id().to_string();
        manager.set_endpoint(endpoint.clone());

        assert!(manager.latest_self_announce_action().await.is_none());

        *manager.latest_ticket.lock().await = Some("stale-ticket".to_string());
        *manager.latest_ticket.lock().await = Some("fresh-ticket".to_string());

        match manager.latest_self_announce_action().await {
            Some(ControlAction::PeerAnnounce { peer_id, ticket }) => {
                assert_eq!(peer_id, own_id);
                assert_eq!(ticket, "fresh-ticket");
            }
            other => panic!("expected fresh self PeerAnnounce, got {other:?}"),
        }

        endpoint.close().await;
    }

    #[tokio::test]
    async fn liveness_does_not_disconnect_after_legacy_fifteen_second_idle() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (_mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, peer_id) =
            connected_call_pair(event_tx_a, event_tx_b.clone()).await;
        let mut rx_b = event_tx_b.subscribe();

        set_peer_liveness(&mgr_b, &peer_id, 15_001, PeerConnectionKind::Connected).await;
        mgr_b.maintain_peer_liveness().await;

        assert!(mgr_b.peers.lock().await.contains_key(&peer_id));
        let disconnected = timeout(Duration::from_millis(250), async {
            loop {
                match rx_b.recv().await {
                    Ok(Event::PeerDisconnected { peer_id }) => break Some(peer_id),
                    Ok(_) => {}
                    Err(_) => break None,
                }
            }
        })
        .await;
        assert!(
            disconnected.is_err(),
            "15s idle peer should not be disconnected"
        );

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn liveness_marks_connected_peer_suspect_without_removing_it() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (_mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, peer_id) =
            connected_call_pair(event_tx_a, event_tx_b.clone()).await;
        let mut rx_b = event_tx_b.subscribe();

        set_peer_liveness(
            &mgr_b,
            &peer_id,
            SUSPECT_AFTER_MS + 1,
            PeerConnectionKind::Connected,
        )
        .await;
        mgr_b.maintain_peer_liveness().await;

        timeout(Duration::from_secs(2), async {
            loop {
                match rx_b.recv().await {
                    Ok(Event::PeerConnectionStatusChanged {
                        peer_id: id,
                        status,
                        ..
                    }) if id == peer_id && status == PeerConnectionKind::Suspect => {
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for suspect status");
        assert!(mgr_b.peers.lock().await.contains_key(&peer_id));

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn liveness_reconnecting_without_ticket_keeps_peer_until_final_timeout() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (_mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, peer_id) =
            connected_call_pair(event_tx_a, event_tx_b.clone()).await;
        let mut rx_b = event_tx_b.subscribe();
        mgr_b.peer_tickets.lock().await.remove(&peer_id);

        set_peer_liveness(
            &mgr_b,
            &peer_id,
            RECONNECT_AFTER_MS + 1,
            PeerConnectionKind::Suspect,
        )
        .await;
        mgr_b.maintain_peer_liveness().await;

        timeout(Duration::from_secs(2), async {
            loop {
                match rx_b.recv().await {
                    Ok(Event::PeerConnectionStatusChanged {
                        peer_id: id,
                        status,
                        reason,
                    }) if id == peer_id && status == PeerConnectionKind::Suspect => {
                        assert_eq!(
                            reason.as_deref(),
                            Some(
                                "peer liveness is stale; waiting for fresh peer ticket or activity"
                            )
                        );
                        break;
                    }
                    Ok(Event::PeerConnectionStatusChanged {
                        peer_id: id,
                        status,
                        ..
                    }) if id == peer_id && status == PeerConnectionKind::Reconnecting => {
                        panic!("no-ticket suspect peer should not enter reconnecting status");
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for suspect no-ticket status");

        {
            let peers = mgr_b.peers.lock().await;
            let peer = peers.get(&peer_id).expect("peer should remain cached");
            assert_eq!(peer.connection_status, PeerConnectionKind::Suspect);
        }

        let no_reconnecting_or_disconnected = timeout(Duration::from_millis(250), async {
            loop {
                match rx_b.recv().await {
                    Ok(Event::PeerConnectionStatusChanged {
                        peer_id: id,
                        status: PeerConnectionKind::Reconnecting,
                        ..
                    }) if id == peer_id => break false,
                    Ok(Event::PeerDisconnected { peer_id: id }) if id == peer_id => break false,
                    Ok(_) => {}
                    Err(_) => break true,
                }
            }
        })
        .await;
        assert!(
            no_reconnecting_or_disconnected.is_err(),
            "no-ticket suspect peer should not emit reconnecting or disconnect immediately"
        );

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn liveness_reconnect_attempt_uses_latest_cached_ticket_record() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (_mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, peer_id) =
            connected_call_pair(event_tx_a, event_tx_b).await;

        assert!(
            mgr_b
                .upsert_peer_ticket(&peer_id, &node::generate_ticket(&endpoint_a))
                .await
        );
        assert!(
            mgr_b
                .upsert_peer_ticket(&peer_id, "not-a-valid-ticket")
                .await
        );
        set_peer_liveness(
            &mgr_b,
            &peer_id,
            RECONNECT_AFTER_MS + 1,
            PeerConnectionKind::Reconnecting,
        )
        .await;

        mgr_b.maintain_peer_liveness().await;

        timeout(Duration::from_secs(2), async {
            loop {
                let record = mgr_b
                    .peer_tickets
                    .lock()
                    .await
                    .get(&peer_id)
                    .expect("ticket record should remain cached")
                    .clone();
                if record.ticket == "not-a-valid-ticket" && record.dial_failures == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("timed out waiting for latest cached ticket reconnect attempt");
        assert!(mgr_b.peers.lock().await.contains_key(&peer_id));

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn liveness_final_timeout_disconnects_and_removes_peer_with_reason() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (_mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, peer_id) =
            connected_call_pair(event_tx_a, event_tx_b.clone()).await;
        let mut rx_b = event_tx_b.subscribe();

        set_peer_liveness(
            &mgr_b,
            &peer_id,
            DISCONNECT_AFTER_MS + 1,
            PeerConnectionKind::Reconnecting,
        )
        .await;
        mgr_b.maintain_peer_liveness().await;

        timeout(Duration::from_secs(2), async {
            let mut saw_disconnect = false;
            let mut saw_status_reason = false;
            loop {
                match rx_b.recv().await {
                    Ok(Event::PeerDisconnected { peer_id: id }) if id == peer_id => {
                        saw_disconnect = true;
                    }
                    Ok(Event::PeerConnectionStatusChanged {
                        peer_id: id,
                        status: PeerConnectionKind::Disconnected,
                        reason,
                    }) if id == peer_id && reason.as_deref() == Some("peer timeout") => {
                        saw_status_reason = true;
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }

                if saw_disconnect && saw_status_reason {
                    break;
                }
            }
        })
        .await
        .expect("timed out waiting for final disconnect with reason");
        assert!(!mgr_b.peers.lock().await.contains_key(&peer_id));

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    /// RFC 4648 base32 without padding — the non-hex form `PublicKey` parses.
    fn base32_nopad(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let mut out = String::new();
        let (mut buffer, mut bits) = (0u32, 0u32);
        for &byte in bytes {
            buffer = (buffer << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(ALPHABET[((buffer >> bits) & 31) as usize] as char);
            }
        }
        if bits > 0 {
            out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
        }
        out
    }

    #[test]
    fn contact_ids_are_canonicalized_so_any_encoding_matches_the_remote_id() {
        let key = test_public_key();
        let hex = key.to_string();
        let base32 = base32_nopad(key.as_bytes());
        assert_eq!(canonical_node_id(&base32).as_deref(), Some(hex.as_str()));
        assert_eq!(
            canonical_node_id(&base32.to_lowercase()).as_deref(),
            Some(hex.as_str())
        );
        assert_eq!(
            canonical_node_id(&hex.to_uppercase()).as_deref(),
            Some(hex.as_str())
        );
        assert_eq!(canonical_node_id("not-a-node-id"), None);

        // Trust lookups use the canonical id.
        let (event_tx, _) = broadcast::channel::<Event>(4);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(1);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(1);
        let mgr = test_manager(event_tx, audio_tx, video_tx);
        assert_eq!(mgr.peer_trust(&hex), PeerTrust::Unknown);
        trust(&mgr, &canonical_node_id(&base32).unwrap());
        assert_eq!(mgr.peer_trust(&hex), PeerTrust::Trusted);
        mgr.storage().set_contact_blocked(&hex, true).unwrap();
        assert_eq!(mgr.peer_trust(&hex), PeerTrust::Blocked);
    }

    #[test]
    fn call_close_reasons_are_classified_explicitly() {
        use iroh::endpoint::ApplicationClose;
        use CallCloseDisposition::{ForgetTicket, KeepTicket, Reconnect};

        let app = |reason: &'static [u8]| {
            classify_call_close(&ConnectionError::ApplicationClosed(ApplicationClose {
                error_code: 0u32.into(),
                reason: Bytes::from_static(reason),
            }))
        };

        // Real hang-ups / teardowns forget the ticket.
        for reason in [
            CLOSE_CALL_ENDED,
            CLOSE_PEER_TIMEOUT,
            CLOSE_CALL_NOT_ACTIVE,
            CLOSE_RECONNECT_NO_LONGER_WANTED,
            b"",
        ] {
            assert_eq!(
                app(reason),
                ForgetTicket,
                "{:?}",
                String::from_utf8_lossy(reason)
            );
        }
        // Replacement / arbitration closes reach peers still in the call.
        for reason in [
            CLOSE_DUPLICATE_CALL_CONNECTION,
            CLOSE_REPLACED_CALL_CONNECTION,
            CLOSE_STALE_CALL_CONNECTION,
            CLOSE_PEER_REJOINED_GOSSIP,
            CLOSE_SUPERSEDED_BY_REDIAL,
            b"some_future_reason",
        ] {
            assert_eq!(
                app(reason),
                KeepTicket,
                "{:?}",
                String::from_utf8_lossy(reason)
            );
        }
        // A reset chat/control stream can only be replaced by a new connection.
        assert_eq!(app(CLOSE_CONTROL_STREAM_STALLED), Reconnect);
        assert_eq!(app(CLOSE_CHAT_STREAM_STALLED), Reconnect);
        assert_eq!(classify_call_close(&ConnectionError::TimedOut), Reconnect);
        assert_eq!(
            classify_call_close(&ConnectionError::LocallyClosed),
            Reconnect
        );
        assert_eq!(classify_call_close(&ConnectionError::Reset), KeepTicket);
    }

    #[tokio::test]
    async fn ungraceful_close_marks_peer_reconnecting_and_redials_successfully() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (_mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, peer_id) =
            connected_call_pair(event_tx_a, event_tx_b.clone()).await;
        let mut rx_b = event_tx_b.subscribe();

        // A cached ticket is exactly what `maintain_peer_liveness` relies on
        // too — in production both sides get one via the mutual self-announce
        // exchange right after connecting (see `setup_connection`).
        mgr_b
            .upsert_peer_ticket(&peer_id, &node::generate_ticket(&endpoint_a))
            .await;
        let connection_id = mgr_b
            .peers
            .lock()
            .await
            .get(&peer_id)
            .expect("peer should be connected")
            .connection
            .stable_id();

        let began = mgr_b
            .try_begin_peer_reconnect(&peer_id, connection_id)
            .await;
        assert!(
            began,
            "a silent drop with a cached ticket should start a reconnect"
        );

        timeout(Duration::from_secs(2), async {
            loop {
                match rx_b.recv().await {
                    Ok(Event::PeerConnectionStatusChanged {
                        peer_id: id,
                        status: PeerConnectionKind::Reconnecting,
                        ..
                    }) if id == peer_id => break,
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for reconnecting status");

        // The peer must stay cached while the redial is in flight — this is
        // exactly the structurally-unreachable path the bug report described:
        // a mid-call drop must not end the call outright.
        assert!(mgr_b.peers.lock().await.contains_key(&peer_id));

        // The cached ticket still points at a live listener, so the reconnect
        // should succeed and bring the peer back to Connected — reusing the
        // ordinary PeerConnected path, not a new protocol.
        timeout(Duration::from_secs(10), async {
            loop {
                match rx_b.recv().await {
                    Ok(Event::PeerConnected { peer_id: id }) if id == peer_id => break,
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for reconnect to succeed");

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn stalled_control_stream_closes_connection_and_redials() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(256);
        let (mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, peer_id) =
            connected_call_pair(event_tx_a, event_tx_b.clone()).await;
        let mut rx_b = event_tx_b.subscribe();
        mgr_b
            .upsert_peer_ticket(&peer_id, &node::generate_ticket(&endpoint_a))
            .await;
        let old_connection = mgr_b.peers.lock().await[&peer_id].connection.clone();

        // What write_call_frame does once a control write stalls and the
        // stream has been reset.
        old_connection.close(0u32.into(), CallStream::Control.stall_close_reason());

        // Our own watcher sees the connection closed under a live entry and
        // redials instead of dropping the peer.
        timeout(Duration::from_secs(10), async {
            loop {
                match rx_b.recv().await {
                    Ok(Event::PeerDisconnected { peer_id: id }) if id == peer_id => {
                        panic!("a stalled stream must not end the call");
                    }
                    Ok(Event::PeerConnected { peer_id: id }) if id == peer_id => break,
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for the redial after a stalled stream");

        let new_connection_id = mgr_b.peers.lock().await[&peer_id].connection.stable_id();
        assert_ne!(new_connection_id, old_connection.stable_id());
        let b_id = endpoint_b.id().to_string();
        timeout(Duration::from_secs(10), async {
            while !mgr_a.call_peer_connected(&b_id).await {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("A should accept the redial");
        mgr_b
            .send_control(&peer_id, &ControlAction::Heartbeat)
            .await
            .expect("control works on the new connection");

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn ungraceful_close_without_cached_ticket_declines_reconnect() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (_mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, peer_id) =
            connected_call_pair(event_tx_a, event_tx_b).await;

        let connection_id = mgr_b
            .peers
            .lock()
            .await
            .get(&peer_id)
            .expect("peer should be connected")
            .connection
            .stable_id();

        let began = mgr_b
            .try_begin_peer_reconnect(&peer_id, connection_id)
            .await;
        assert!(!began, "no cached ticket means there is nothing to redial");

        let peers = mgr_b.peers.lock().await;
        let peer = peers.get(&peer_id).expect("peer should remain cached");
        assert_eq!(peer.connection_status, PeerConnectionKind::Connected);
        drop(peers);

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn peer_hangup_reason_evicts_remote_side_immediately_without_reconnect_attempt() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, peer_id) =
            connected_call_pair(event_tx_a.clone(), event_tx_b).await;
        let mut rx_a = event_tx_a.subscribe();
        let b_id = endpoint_b.id().to_string();

        // mgr_b hangs up — this sends an explicit "call ended" CONNECTION_CLOSE
        // to mgr_a, distinct from a silent idle-timeout.
        mgr_b.disconnect_peer(&peer_id).await.unwrap();

        timeout(Duration::from_secs(5), async {
            loop {
                match rx_a.recv().await {
                    Ok(Event::PeerDisconnected { peer_id: id }) if id == b_id => break,
                    Ok(Event::PeerConnectionStatusChanged {
                        peer_id: id,
                        status: PeerConnectionKind::Reconnecting,
                        ..
                    }) if id == b_id => {
                        panic!("an explicit hangup must not trigger a reconnect attempt");
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for immediate disconnect after explicit hangup");

        assert!(!mgr_a.peers.lock().await.contains_key(&b_id));

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn dm_connection_status_uses_dm_events_without_peer_status_events() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a, audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b.clone(), audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();

        let mut rx_b = event_tx_b.subscribe();
        mgr_b
            .connect_dm(&endpoint_a.id().to_string())
            .await
            .unwrap();

        timeout(Duration::from_secs(10), async {
            loop {
                match rx_b.recv().await {
                    Ok(Event::DmConnected { peer_id })
                        if peer_id == endpoint_a.id().to_string() =>
                    {
                        break;
                    }
                    Ok(Event::PeerConnectionStatusChanged { .. }) => {
                        panic!("DM connect emitted peer-level connection status event");
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for DM connection");

        let unexpected_peer_status = timeout(Duration::from_millis(500), async {
            loop {
                match rx_b.recv().await {
                    Ok(Event::PeerConnectionStatusChanged { .. }) => break true,
                    Ok(_) => {}
                    Err(_) => break false,
                }
            }
        })
        .await;
        assert!(
            unexpected_peer_status.is_err(),
            "DM lifecycle should not emit peer-level connection status events"
        );

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn send_dm_connects_before_writing() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a.clone(), audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b, audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();

        wait_for_relay_addr(&endpoint_a).await;

        let mut rx_a = event_tx_a.subscribe();
        mgr_b
            .send_dm(
                &endpoint_a.id().to_string(),
                &DmMessage::Text {
                    content: "hello without explicit connect".to_string(),
                    timestamp: 1,
                    id: None,
                    reply_to_id: None,
                    reply_preview: None,
                },
            )
            .await
            .unwrap();

        timeout(Duration::from_secs(10), async {
            loop {
                match rx_a.recv().await {
                    Ok(Event::DmReceived {
                        peer_id,
                        message:
                            DmMessage::Text {
                                content, timestamp, ..
                            },
                        ..
                    }) if peer_id == endpoint_b.id().to_string()
                        && content == "hello without explicit connect"
                        && timestamp == 1 =>
                    {
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for ensured DM send");
        assert!(mgr_b.dm_peer_connected(&endpoint_a.id().to_string()).await);

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn send_dm_reconnects_once_after_unavailable_stream() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a.clone(), audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b, audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();

        wait_for_relay_addr(&endpoint_a).await;

        mgr_b
            .connect_dm(&endpoint_a.id().to_string())
            .await
            .unwrap();
        take_dm_send_stream(&mgr_b, &endpoint_a.id().to_string()).await;

        let mut rx_a = event_tx_a.subscribe();
        mgr_b
            .send_dm(
                &endpoint_a.id().to_string(),
                &DmMessage::Text {
                    content: "retry after stale stream".to_string(),
                    timestamp: 2,
                    id: None,
                    reply_to_id: None,
                    reply_preview: None,
                },
            )
            .await
            .unwrap();

        timeout(Duration::from_secs(10), async {
            loop {
                match rx_a.recv().await {
                    Ok(Event::DmReceived {
                        peer_id,
                        message:
                            DmMessage::Text {
                                content, timestamp, ..
                            },
                        ..
                    }) if peer_id == endpoint_b.id().to_string()
                        && content == "retry after stale stream"
                        && timestamp == 2 =>
                    {
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for retried DM send");
        assert!(mgr_b.dm_peer_connected(&endpoint_a.id().to_string()).await);

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn send_dm_frame_strict_surfaces_unavailable_stream_without_reconnect() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a.clone(), audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b, audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();

        wait_for_relay_addr(&endpoint_a).await;

        mgr_b
            .connect_dm(&endpoint_a.id().to_string())
            .await
            .unwrap();
        take_dm_send_stream(&mgr_b, &endpoint_a.id().to_string()).await;

        let mut rx_a = event_tx_a.subscribe();
        // Mid-transfer frame sends must NOT transparently reconnect: file
        // receiver state is stream-local, so a chunk on a fresh stream would
        // silently vanish. (ensure_dm_connected is the transfer-START repair
        // path and is intentionally allowed to re-dial.)
        let err = mgr_b
            .send_dm_frame_strict(
                &endpoint_a.id().to_string(),
                &DmMessage::Text {
                    content: "strict-transfer".to_string(),
                    timestamp: 0,
                    id: None,
                    reply_to_id: None,
                    reply_preview: None,
                },
            )
            .await
            .expect_err("strict DM send should surface stale stream failure");
        assert!(
            err.to_string().contains("without retry"),
            "unexpected error: {err}"
        );

        let received_file_frame = timeout(Duration::from_millis(500), async {
            loop {
                match rx_a.recv().await {
                    Ok(Event::DmReceived {
                        message: DmMessage::Text { content, .. },
                        ..
                    }) if content == "strict-transfer" => break true,
                    Ok(_) => {}
                    Err(_) => break false,
                }
            }
        })
        .await;
        assert!(
            received_file_frame.is_err(),
            "strict file frame should not be retried onto a fresh DM stream"
        );

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn dm_entry_with_empty_send_slot_is_evicted_and_redial_recovers() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a.clone(), audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = Arc::new(test_manager(event_tx_b, audio_tx_b, video_tx_b));

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();
        let router_b = Router::builder(endpoint_b.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_b.clone()))
            .spawn();
        wait_for_relay_addr(&endpoint_a).await;
        wait_for_relay_addr(&endpoint_b).await;

        let a_id = endpoint_a.id().to_string();
        let b_id = endpoint_b.id().to_string();
        mgr_b.connect_dm(&a_id).await.unwrap();
        timeout(Duration::from_secs(10), async {
            while !mgr_a.dm_peer_connected(&b_id).await {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("A should register B's inbound DM stream");

        // Simulate a write timeout on A: the stream was taken out of its slot.
        let stale_id = take_dm_send_stream(&mgr_a, &b_id).await;

        // The same connection re-presenting its stream keeps the entry...
        assert!(!mgr_a.evict_stale_dm_entry(&b_id, Some(stale_id)).await);
        assert!(mgr_a.dm_peers.lock().await.contains_key(&b_id));
        // ...any other candidate evicts it rather than arbitrating against it.
        assert!(mgr_a.evict_stale_dm_entry(&b_id, None).await);
        assert!(!mgr_a.dm_peers.lock().await.contains_key(&b_id));

        // The eviction closed the dedicated connection, so B drops its entry
        // too and A's redial isn't rejected by B's arbitration.
        timeout(Duration::from_secs(10), async {
            while mgr_b.dm_peers.lock().await.contains_key(&a_id) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("B should drop its entry once A closes the stale connection");

        mgr_a.ensure_dm_connected(&b_id).await.unwrap();
        mgr_a
            .send_dm_frame_strict(&b_id, &DmMessage::Heartbeat)
            .await
            .expect("a frame must go out on the redialed stream");

        router_a.shutdown().await.ok();
        router_b.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn file_reject_marks_the_senders_offer_rejected_with_the_real_id() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a, audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b.clone(), audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());
        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();
        wait_for_relay_addr(&endpoint_a).await;

        let a_id = endpoint_a.id().to_string();
        let b_id = endpoint_b.id().to_string();
        trust(&mgr_a, &b_id);
        trust(&mgr_b, &a_id);
        let file_id = uuid::Uuid::new_v4().to_string();
        mgr_b
            .storage()
            .insert_dm_message(&crate::storage::StoredDmMessage {
                id: file_id.clone(),
                peer_id: a_id.clone(),
                direction: "out".into(),
                kind: "file".into(),
                content: String::new(),
                file_name: Some("x.bin".into()),
                file_size: Some(4),
                file_hash: Some(iroh_blobs::Hash::new(b"abcd").to_hex()),
                local_path: None,
                status: "offered".into(),
                fail_reason: None,
                timestamp: 1,
                is_read: true,
                is_request: false,
                reply_to_id: None,
                reply_preview: None,
                voice_duration_ms: None,
            })
            .unwrap();

        // A declines: B's row becomes rejected and B's UI hears about it.
        let mut rx_b = event_tx_b.subscribe();
        mgr_b.ensure_dm_connected(&a_id).await.unwrap();
        timeout(Duration::from_secs(10), async {
            while !mgr_a.dm_peer_connected(&b_id).await {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        mgr_a
            .send_dm(
                &b_id,
                &DmMessage::FileReject {
                    id: file_id.clone(),
                    reason: "no thanks".into(),
                },
            )
            .await
            .unwrap();
        let reason = timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(Event::DmFileTransferFailed {
                    peer_id,
                    file_id: seen,
                    reason,
                }) = rx_b.recv().await
                {
                    if peer_id == a_id && seen == file_id {
                        break reason;
                    }
                }
            }
        })
        .await
        .expect("the sender should learn the file was rejected");
        assert_eq!(reason.as_deref(), Some("no thanks"));
        let row = mgr_b.storage().get_dm_message(&file_id).unwrap().unwrap();
        assert_eq!(row.status, "rejected");

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn duplicate_dm_stream_on_call_connection_does_not_close_call_connection() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a.clone(), audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b, audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_ALPN, NafaqProtocol::new(mgr_a.clone()))
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();

        mgr_a.set_call_session_active(true);
        mgr_b.set_call_session_active(true);
        let mut rx_a = event_tx_a.subscribe();
        let addr_a = node::parse_ticket(&node::generate_ticket(&endpoint_a))
            .unwrap()
            .endpoint_addr()
            .clone();
        let peer_id = mgr_b.connect_to_peer(&endpoint_b, addr_a).await.unwrap();

        let call_connection = {
            let peers = mgr_b.peers.lock().await;
            peers
                .get(&peer_id)
                .expect("call peer should be stored")
                .connection
                .clone()
        };

        mgr_b
            .connect_dm(&endpoint_a.id().to_string())
            .await
            .unwrap();

        timeout(Duration::from_secs(10), async {
            loop {
                match rx_a.recv().await {
                    Ok(Event::DmConnected { peer_id })
                        if peer_id == endpoint_b.id().to_string() =>
                    {
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for inbound DM connection");

        let (mut redundant_send, _redundant_recv) = call_connection.open_bi().await.unwrap();
        redundant_send.write_all(&[STREAM_DM]).await.unwrap();

        let closed = timeout(Duration::from_millis(750), call_connection.closed()).await;
        assert!(
            closed.is_err(),
            "duplicate DM stream over call connection closed the call connection"
        );

        mgr_b.send_chat(&peer_id, "call-still-alive").await.unwrap();
        timeout(Duration::from_secs(10), async {
            loop {
                match rx_a.recv().await {
                    Ok(Event::ChatReceived { peer_id, message })
                        if peer_id == endpoint_b.id().to_string()
                            && message == "call-still-alive" =>
                    {
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for chat over call connection after duplicate DM stream");

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn duplicate_dedicated_dm_flood_drains_one_frame_per_duplicate() {
        let _net = crate::test_support::network_permit().await;
        const DUPLICATE_COUNT: usize = 4;

        let (event_tx_a, _) = broadcast::channel::<Event>(128);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a.clone(), audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(128);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = Arc::new(test_manager(event_tx_b.clone(), audio_tx_b, video_tx_b));

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();
        let router_b = Router::builder(endpoint_b.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_b.clone()))
            .spawn();

        let a_id = endpoint_a.id().to_string();
        let b_id = endpoint_b.id().to_string();
        let (high_mgr, high_endpoint, low_mgr, low_endpoint, high_events, low_id) = if a_id > b_id {
            (
                mgr_a.clone(),
                endpoint_a.clone(),
                mgr_b.clone(),
                endpoint_b.clone(),
                event_tx_a.clone(),
                b_id.clone(),
            )
        } else {
            (
                mgr_b.clone(),
                endpoint_b.clone(),
                mgr_a.clone(),
                endpoint_a.clone(),
                event_tx_b.clone(),
                a_id.clone(),
            )
        };

        wait_for_relay_addr(&endpoint_a).await;
        wait_for_relay_addr(&endpoint_b).await;
        let mut rx_high = high_events.subscribe();
        high_mgr.connect_dm(&low_id).await.unwrap();
        timeout(Duration::from_secs(10), async {
            loop {
                match rx_high.recv().await {
                    Ok(Event::DmConnected { peer_id }) if peer_id == low_id => break,
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for baseline DM connection");

        let high_addr = iroh::EndpointAddr::new(high_endpoint.id())
            .with_relay_url(node::RELAY_URL_PARSED.clone());
        let mut duplicate_connections = Vec::with_capacity(DUPLICATE_COUNT);
        for index in 0..DUPLICATE_COUNT {
            let connection = low_endpoint
                .connect(high_addr.clone(), node::NAFAQ_DM_ALPN)
                .await
                .unwrap();
            let (mut send, _recv) = open_typed_bi_stream(&connection, STREAM_DM, "duplicate DM")
                .await
                .unwrap();
            let first = DmMessage::Text {
                content: format!("duplicate-first-{index}"),
                timestamp: index as u64,
                id: None,
                reply_to_id: None,
                reply_preview: None,
            };
            let second = DmMessage::Text {
                content: format!("duplicate-second-{index}"),
                timestamp: index as u64,
                id: None,
                reply_to_id: None,
                reply_preview: None,
            };
            crate::messages::write_framed(&mut send, &serde_json::to_vec(&first).unwrap())
                .await
                .ok();
            crate::messages::write_framed(&mut send, &serde_json::to_vec(&second).unwrap())
                .await
                .ok();
            duplicate_connections.push(connection);
        }

        let mut first_count = 0usize;
        timeout(Duration::from_secs(10), async {
            while first_count < DUPLICATE_COUNT {
                match rx_high.recv().await {
                    Ok(Event::DmReceived {
                        message: DmMessage::Text { content, .. },
                        ..
                    }) if content.starts_with("duplicate-first-") => first_count += 1,
                    Ok(Event::DmReceived {
                        message: DmMessage::Text { content, .. },
                        ..
                    }) if content.starts_with("duplicate-second-") => {
                        panic!("duplicate drain spawned persistent reader and delivered {content}");
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for one drained frame per duplicate DM connection");

        let second_frame = timeout(Duration::from_millis(750), async {
            loop {
                match rx_high.recv().await {
                    Ok(Event::DmReceived {
                        message: DmMessage::Text { content, .. },
                        ..
                    }) if content.starts_with("duplicate-second-") => break Some(content),
                    Ok(_) => {}
                    Err(_) => break None,
                }
            }
        })
        .await;
        assert!(
            second_frame.is_err(),
            "duplicate DM drain delivered more than one frame per duplicate connection"
        );

        low_mgr
            .send_dm(
                &high_endpoint.id().to_string(),
                &DmMessage::Text {
                    content: "dm-survived-duplicate-flood".to_string(),
                    timestamp: 99,
                    id: None,
                    reply_to_id: None,
                    reply_preview: None,
                },
            )
            .await
            .unwrap();
        timeout(Duration::from_secs(10), async {
            loop {
                match rx_high.recv().await {
                    Ok(Event::DmReceived {
                        message: DmMessage::Text { content, .. },
                        ..
                    }) if content == "dm-survived-duplicate-flood" => break,
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for DM after duplicate flood");

        drop(duplicate_connections);
        router_a.shutdown().await.ok();
        router_b.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn emits_single_disconnect_when_remote_endpoint_closes() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a.clone(), audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = Arc::new(test_manager(event_tx_b, audio_tx_b, video_tx_b));

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_ALPN, NafaqProtocol::new(mgr_a.clone()))
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();

        mgr_a.set_call_session_active(true);
        mgr_b.set_call_session_active(true);
        let mut rx_a = event_tx_a.subscribe();
        let addr_a = node::parse_ticket(&node::generate_ticket(&endpoint_a))
            .unwrap()
            .endpoint_addr()
            .clone();

        mgr_b.connect_to_peer(&endpoint_b, addr_a).await.unwrap();

        let connected_peer = timeout(Duration::from_secs(10), async {
            loop {
                match rx_a.recv().await {
                    Ok(Event::PeerConnected { peer_id }) => break peer_id,
                    Ok(_) => {}
                    Err(_) => continue,
                }
            }
        })
        .await
        .unwrap();

        endpoint_b.close().await;

        let disconnected_peer = timeout(Duration::from_secs(15), async {
            loop {
                match rx_a.recv().await {
                    Ok(Event::PeerDisconnected { peer_id }) => break peer_id,
                    Ok(_) => {}
                    Err(_) => continue,
                }
            }
        })
        .await
        .unwrap();

        assert_eq!(disconnected_peer, connected_peer);

        let second_disconnect = timeout(Duration::from_millis(750), async {
            loop {
                match rx_a.recv().await {
                    Ok(Event::PeerDisconnected { peer_id }) => break Some(peer_id),
                    Ok(_) => {}
                    Err(_) => break None,
                }
            }
        })
        .await;
        assert!(
            second_disconnect.is_err(),
            "received duplicate disconnect event"
        );

        router_a.shutdown().await.ok();
        endpoint_a.close().await;
    }

    async fn wait_for_selected_relay(conn: &Connection) {
        timeout(Duration::from_secs(10), async {
            loop {
                let paths = conn.paths();
                if paths
                    .iter()
                    .any(|path| path.is_selected() && path.is_relay())
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("timed out waiting for relay path selection");
    }

    #[tokio::test]
    async fn two_nodes_connect_via_relay_only_addr() {
        let _net = crate::test_support::network_permit().await;
        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();

        let relay_only_addr = wait_for_relay_addr(&endpoint_a).await;

        let accept_task = tokio::spawn({
            let endpoint_a = endpoint_a.clone();
            async move {
                timeout(Duration::from_secs(30), async {
                    endpoint_a.accept().await.unwrap().await.unwrap()
                })
                .await
                .expect("timed out accepting relay connection")
            }
        });

        let conn_b = timeout(
            Duration::from_secs(30),
            endpoint_b.connect(relay_only_addr, node::NAFAQ_ALPN),
        )
        .await
        .expect("timed out dialing relay-only address")
        .unwrap();

        let conn_a = accept_task.await.unwrap();

        wait_for_selected_relay(&conn_a).await;
        wait_for_selected_relay(&conn_b).await;

        let mut send = conn_b.open_uni().await.unwrap();
        send.write_all(b"relay-ok").await.unwrap();
        send.finish().unwrap();

        let mut recv = timeout(Duration::from_secs(10), conn_a.accept_uni())
            .await
            .expect("timed out waiting for unidirectional stream")
            .unwrap();
        let mut buf = [0u8; 8];
        recv.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"relay-ok");

        conn_b.close(0u32.into(), b"done");
        conn_a.close(0u32.into(), b"done");
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn call_decline_only_closes_the_session_for_our_pending_invite() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx, _) = broadcast::channel::<Event>(16);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let mgr = test_manager(event_tx, audio_tx, video_tx);

        mgr.set_call_session_active(true);
        mgr.record_pending_invitee("callee");
        mgr.record_pending_invitee("callee-2");

        // A stray decline from someone we didn't invite leaves the gate open.
        assert!(!mgr.handle_call_decline("someone-else").await);
        assert!(mgr.is_call_session_active());

        // One of two invitees declining keeps it open for the other.
        assert!(mgr.handle_call_decline("callee").await);
        assert!(mgr.is_call_session_active());

        assert!(mgr.handle_call_decline("callee-2").await);
        assert!(!mgr.is_call_session_active());
        assert!(mgr.lock_pending_invitees().is_empty());
    }

    /// Waits until `mgr` learned (via `Capabilities`) that `peer_id` reads
    /// GOP streams.
    async fn wait_for_gop_video(mgr: &ConnectionManager, peer_id: &str) {
        timeout(Duration::from_secs(10), async {
            while !mgr
                .peers
                .lock()
                .await
                .get(peer_id)
                .is_some_and(|peer| peer.video_writer.gop_video_enabled())
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("peer should advertise gop_video");
    }

    fn key(n: u8) -> Vec<u8> {
        vec![0, 0, 0, 1, 0x65, n]
    }

    fn delta(n: u8) -> Vec<u8> {
        vec![0, 0, 0, 1, 0x41, n]
    }

    async fn frames_arrive_in_order_starting_at_a_keyframe(gop: bool) {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, _peer_id) =
            connected_call_pair(event_tx_a, event_tx_b).await;
        let a_id = endpoint_a.id().to_string();
        let b_id = endpoint_b.id().to_string();
        let mut video_rx = mgr_a.video_media_tx.subscribe();
        wait_for_gop_video(&mgr_b, &a_id).await;
        wait_for_gop_video(&mgr_a, &b_id).await;
        if !gop {
            // Talk to A like a 0.14.x peer: one frame per STREAM_VIDEO stream.
            mgr_b.peers.lock().await[&a_id].video_writer.disable_gop_video();
        }

        // Deltas before any keyframe are useless to a fresh decoder: the
        // writer must hold them back (and ask the encoder for a keyframe).
        mgr_b.send_video_frame_layer(VideoLayer::High, delta(0).into(), 0).await;
        let demand = mgr_b.take_layer_demand(false).await.unwrap();
        assert!(demand.need_high && demand.high_keyframe && !demand.need_low);

        let mut sent = Vec::new();
        for n in 1..=6u8 {
            let frame = if n == 1 { key(n) } else { delta(n) };
            mgr_b
                .send_video_frame_layer(VideoLayer::High, frame.clone().into(), n as u64)
                .await;
            sent.push(frame);
            tokio::time::sleep(Duration::from_millis(30)).await;
        }

        let mut received = Vec::new();
        timeout(Duration::from_secs(10), async {
            while received.len() < sent.len() {
                let packet = video_rx.recv().await.unwrap();
                received.push(packet.payload);
            }
        })
        .await
        .expect("all frames delivered");
        assert_eq!(received, sent);

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn gop_video_frames_arrive_in_order_starting_at_a_keyframe() {
        frames_arrive_in_order_starting_at_a_keyframe(true).await;
    }

    #[tokio::test]
    async fn legacy_video_frames_arrive_in_order_starting_at_a_keyframe() {
        frames_arrive_in_order_starting_at_a_keyframe(false).await;
    }

    /// The next frame A's pipeline gets within 400 ms (subscribed now).
    fn next_frame(rx: &broadcast::Receiver<VideoPacket>) -> impl Future<Output = Option<Vec<u8>>> {
        let mut rx = rx.resubscribe();
        async move {
            timeout(Duration::from_millis(400), rx.recv())
                .await
                .ok()
                .map(|packet| packet.unwrap().payload)
        }
    }

    #[tokio::test]
    async fn frames_reach_a_peer_only_on_its_effective_layer() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, _peer_id) =
            connected_call_pair(event_tx_a, event_tx_b).await;
        let a_id = endpoint_a.id().to_string();
        let video_rx = mgr_a.video_media_tx.subscribe();
        wait_for_gop_video(&mgr_b, &a_id).await;
        let levels = |level: u8| HashMap::from([(a_id.clone(), level)]);

        // A newcomer on High: encode High only, with an IDR for it.
        let demand = mgr_b.take_layer_demand(false).await.unwrap();
        assert_eq!(demand.flags(), 0b0101);
        assert_eq!(mgr_b.take_layer_demand(false).await, None);

        // Mild congestion (level 1) keeps High at reduced bitrate; level 2
        // caps A to Low on its own.
        assert_eq!(mgr_b.apply_congestion_levels(&levels(1)).await, 1);
        assert_eq!(mgr_b.apply_congestion_levels(&levels(2)).await, 2);
        let demand = mgr_b.take_layer_demand(false).await.unwrap();
        assert_eq!(demand.flags(), 0b1010, "Low only, with an IDR of it");
        let arrival = next_frame(&video_rx);
        mgr_b.send_video_frame_layer(VideoLayer::High, key(1).into(), 1).await;
        mgr_b.send_video_frame_layer(VideoLayer::Low, key(2).into(), 2).await;
        assert_eq!(arrival.await, Some(key(2)), "the High frame was not sent");

        // Severe congestion: no video until the path recovers.
        mgr_b.apply_congestion_levels(&levels(quality::MAX_LEVEL)).await;
        assert_eq!(mgr_b.take_layer_demand(false).await.unwrap().flags(), 0);
        let arrival = next_frame(&video_rx);
        mgr_b.send_video_frame_layer(VideoLayer::Low, key(3).into(), 3).await;
        mgr_b.send_video_frame_layer(VideoLayer::High, key(4).into(), 4).await;
        assert_eq!(arrival.await, None);

        // Recovered: back on the High layer it asked for.
        assert_eq!(mgr_b.apply_congestion_levels(&levels(0)).await, 0);
        let demand = mgr_b.take_layer_demand(false).await.unwrap();
        assert!(demand.need_high && !demand.need_low);
        let arrival = next_frame(&video_rx);
        mgr_b.send_video_frame_layer(VideoLayer::Low, key(5).into(), 5).await;
        mgr_b.send_video_frame_layer(VideoLayer::High, key(6).into(), 6).await;
        assert_eq!(arrival.await, Some(key(6)));

        // A asks for no video at all.
        mgr_b.set_peer_video_layer(&a_id, VideoLayerRequest::None).await;
        assert_eq!(mgr_b.take_layer_demand(false).await.unwrap().flags(), 0);

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn replacing_a_stale_connection_does_not_announce_a_disconnect() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, a_id) =
            connected_call_pair(event_tx_a.clone(), event_tx_b).await;
        let b_id = endpoint_b.id().to_string();
        let mut rx_a = event_tx_a.subscribe();

        // B redials in the same direction (as it does once it believes the
        // old path is dead) and authenticates: A replaces the entry.
        let addr_a =
            iroh::EndpointAddr::new(endpoint_a.id()).with_relay_url(node::RELAY_URL_PARSED.clone());
        let redial = endpoint_b.connect(addr_a, node::NAFAQ_ALPN).await.unwrap();
        let mgr_b = Arc::new(mgr_b);
        let redial_mgr = mgr_b.clone();
        tokio::spawn(async move {
            let _ = redial_mgr
                .setup_connection(a_id, redial, ConnectionDirection::Outbound)
                .await;
        });

        timeout(Duration::from_secs(10), async {
            loop {
                match rx_a.recv().await.unwrap() {
                    Event::PeerDisconnected { peer_id } if peer_id == b_id => {
                        panic!("replacement surfaced as a disconnect")
                    }
                    Event::PeerConnected { peer_id } if peer_id == b_id => break,
                    _ => {}
                }
            }
        })
        .await
        .expect("replacement connection announced");
        assert!(mgr_a.call_peer_connected(&b_id).await);

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    // ── Ghost-call protocol gate (wave 2) ───────────────────────────────

    #[tokio::test]
    async fn outbound_call_connection_rejected_without_active_call_session() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(16);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a, audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(16);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b, audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_ALPN, NafaqProtocol::new(mgr_a.clone()))
            .spawn();
        mgr_a.set_call_session_active(true);

        // mgr_b's call already ended (flag cleared) while this dial — e.g. a
        // late mesh auto-dial or reconnect — was in flight.
        let addr_a =
            iroh::EndpointAddr::new(endpoint_a.id()).with_relay_url(node::RELAY_URL_PARSED.clone());
        let connection = endpoint_b.connect(addr_a, node::NAFAQ_ALPN).await.unwrap();
        // Our own dial being turned away must surface (join_call fails
        // visibly instead of reporting a join that never happened).
        let err = mgr_b
            .setup_connection(
                endpoint_a.id().to_string(),
                connection.clone(),
                ConnectionDirection::Outbound,
            )
            .await
            .expect_err("a gate-rejected outbound dial must be an error");
        assert!(err.to_string().contains("no active call session"), "{err}");

        assert!(mgr_b.peers.lock().await.is_empty());
        assert!(connection.close_reason().is_some());

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn inbound_call_dial_rejected_without_active_call_session() {
        let _net = crate::test_support::network_permit().await;
        use iroh::endpoint::ApplicationClose;

        let (event_tx_a, _) = broadcast::channel::<Event>(16);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a, audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(16);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b, audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_ALPN, NafaqProtocol::new(mgr_a.clone()))
            .spawn();

        // mgr_a never called create_call/join_call (call_session_active
        // defaults false) — a dial for its ticket must be rejected.
        //
        // Dial with the raw endpoint (bypassing ConnectionManager) so the
        // assertion is purely about what mgr_a's *acceptor* does: QUIC lets a
        // locally-initiated stream open/write succeed before the peer's
        // rejection is observed, so asserting on the dialer-side
        // ConnectionManager's return value would be racy/wrong — the
        // authoritative signal is the close reason the acceptor sends back.
        wait_for_relay_addr(&endpoint_a).await;
        let addr_a =
            iroh::EndpointAddr::new(endpoint_a.id()).with_relay_url(node::RELAY_URL_PARSED.clone());
        let connection = endpoint_b.connect(addr_a, node::NAFAQ_ALPN).await.unwrap();

        let close_reason = timeout(Duration::from_secs(10), connection.closed())
            .await
            .expect("gate should close the connection instead of leaving it open");
        match close_reason {
            ConnectionError::ApplicationClosed(ApplicationClose { reason, .. }) => {
                assert_eq!(&reason[..], b"call_not_active");
            }
            other => panic!("expected call_not_active application close, got {other:?}"),
        }
        assert!(mgr_a.peers.lock().await.is_empty());

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn call_session_deactivates_after_last_peer_disconnects() {
        let _net = crate::test_support::network_permit().await;
        use iroh::endpoint::ApplicationClose;

        let (event_tx_a, _) = broadcast::channel::<Event>(16);
        let (event_tx_b, _) = broadcast::channel::<Event>(16);
        let (mgr_a, _mgr_b, endpoint_a, endpoint_b, router_a, _peer_id) =
            connected_call_pair(event_tx_a, event_tx_b).await;

        let b_id = endpoint_b.id().to_string();
        mgr_a.disconnect_peer(&b_id).await.unwrap();
        assert!(mgr_a.peers.lock().await.is_empty());

        // A stray/late dial for the now-abandoned call session must be
        // rejected — mirrors a callee's join arriving after the caller hung
        // up (or cancelled) and nobody re-armed create_call/join_call.
        let endpoint_c = node::create_test_endpoint().await.unwrap();
        let addr_a =
            iroh::EndpointAddr::new(endpoint_a.id()).with_relay_url(node::RELAY_URL_PARSED.clone());
        let connection = endpoint_c.connect(addr_a, node::NAFAQ_ALPN).await.unwrap();

        let close_reason = timeout(Duration::from_secs(10), connection.closed())
            .await
            .expect("gate should close the connection instead of leaving it open");
        match close_reason {
            ConnectionError::ApplicationClosed(ApplicationClose { reason, .. }) => {
                assert_eq!(&reason[..], b"call_not_active");
            }
            other => panic!("expected call_not_active application close, got {other:?}"),
        }

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_c.close().await;
        endpoint_a.close().await;
    }

    // ── DM delivery ack + dedup (wave 2) ─────────────────────────────────

    #[tokio::test]
    async fn dm_ack_received_after_text_with_id() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a, audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b.clone(), audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();

        wait_for_relay_addr(&endpoint_a).await;

        let mut rx_b = event_tx_b.subscribe();
        let a_id = endpoint_a.id().to_string();
        mgr_b
            .send_dm(
                &a_id,
                &DmMessage::Text {
                    content: "hello".to_string(),
                    timestamp: 1,
                    id: Some("msg-1".to_string()),
                    reply_to_id: None,
                    reply_preview: None,
                },
            )
            .await
            .unwrap();

        timeout(Duration::from_secs(10), async {
            loop {
                match rx_b.recv().await {
                    Ok(Event::DmAckReceived { peer_id, id })
                        if peer_id == a_id && id == "msg-1" =>
                    {
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await
        .expect("timed out waiting for delivery ack");

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn duplicate_text_id_is_deduped_but_still_emits_dm_received_once() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a.clone(), audio_tx_a, video_tx_a));

        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b, audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());

        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();

        wait_for_relay_addr(&endpoint_a).await;

        let mut rx_a = event_tx_a.subscribe();
        let a_id = endpoint_a.id().to_string();
        let msg = DmMessage::Text {
            content: "duplicate-payload".to_string(),
            timestamp: 1,
            id: Some("dup-1".to_string()),
            reply_to_id: None,
            reply_preview: None,
        };
        mgr_b.send_dm(&a_id, &msg).await.unwrap();
        mgr_b.send_dm(&a_id, &msg).await.unwrap();

        let mut received_count = 0usize;
        // Bounded window: count DmReceived for this content, then confirm no
        // second one shows up.
        let _ = timeout(Duration::from_millis(1500), async {
            loop {
                match rx_a.recv().await {
                    Ok(Event::DmReceived {
                        message: DmMessage::Text { content, .. },
                        ..
                    }) if content == "duplicate-payload" => {
                        received_count += 1;
                    }
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        })
        .await;

        assert_eq!(
            received_count, 1,
            "duplicate text id must be deduped to a single DmReceived"
        );

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    // ── Per-call capability auth (nafaq/call/3) ─────────────────────────

    #[tokio::test]
    async fn call_auth_rejects_a_peer_with_the_wrong_room_secret_and_accepts_the_right_one() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a.clone(), audio_tx_a, video_tx_a));
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b, audio_tx_b, video_tx_b);

        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());
        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_ALPN, NafaqProtocol::new(mgr_a.clone()))
            .spawn();
        let mut rx_a = event_tx_a.subscribe();

        mgr_a.set_active_call(Some([1u8; 32]));
        // B knows A's address (e.g. a stale ticket) but not this call's secret.
        mgr_b.set_active_call(Some([2u8; 32]));
        let addr_a = iroh::EndpointAddr::new(endpoint_a.id())
            .with_relay_url(node::RELAY_URL_PARSED.clone());
        let err = mgr_b
            .connect_to_peer(&endpoint_b, addr_a.clone())
            .await
            .expect_err("wrong room secret must be rejected");
        assert!(err.to_string().contains("call authentication"), "{err}");
        assert!(mgr_b.peers.lock().await.is_empty());
        assert!(mgr_a.peers.lock().await.is_empty(), "A must not admit B");
        let leaked = timeout(Duration::from_millis(300), async {
            loop {
                if let Ok(Event::PeerConnected { .. }) = rx_a.recv().await {
                    break;
                }
            }
        })
        .await;
        assert!(leaked.is_err(), "no PeerConnected for an unauthenticated peer");

        // With the right secret the same dial is admitted on both sides.
        mgr_b.set_active_call(Some([1u8; 32]));
        let peer = mgr_b.connect_to_peer(&endpoint_b, addr_a).await.unwrap();
        assert_eq!(peer, endpoint_a.id().to_string());
        let b_id = endpoint_b.id().to_string();
        timeout(Duration::from_secs(10), async {
            while !mgr_a.call_peer_connected(&b_id).await {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("A admits B once it proves the room secret");

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn call_auth_closes_a_raw_dial_that_never_authenticates() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a, audio_tx_a, video_tx_a));
        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_ALPN, NafaqProtocol::new(mgr_a.clone()))
            .spawn();
        mgr_a.set_call_session_active(true);

        let addr_a = iroh::EndpointAddr::new(endpoint_a.id())
            .with_relay_url(node::RELAY_URL_PARSED.clone());
        let raw = endpoint_b.connect(addr_a, node::NAFAQ_ALPN).await.unwrap();
        // Speaks the old protocol: opens a control stream, sends a non-auth frame.
        let (mut send, _recv) = open_typed_bi_stream(&raw, STREAM_CONTROL, "control").await.unwrap();
        crate::messages::write_framed(&mut send, &serde_json::to_vec(&ControlAction::Heartbeat).unwrap())
            .await
            .unwrap();
        let reason = timeout(CALL_AUTH_TIMEOUT + Duration::from_secs(5), raw.closed())
            .await
            .expect("A must close an unauthenticated connection");
        match reason {
            ConnectionError::ApplicationClosed(close) => {
                assert_eq!(close.reason.as_ref(), CLOSE_CALL_AUTH_REJECTED)
            }
            other => panic!("unexpected close {other:?}"),
        }
        assert!(mgr_a.peers.lock().await.is_empty());

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[test]
    fn begin_call_session_reuses_the_room_and_rollback_only_closes_an_empty_session() {
        let (event_tx, _) = broadcast::channel::<Event>(4);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(1);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(1);
        let mgr = test_manager(event_tx, audio_tx, video_tx);
        let (secret, newly) = mgr.begin_call_session();
        assert!(newly);
        let (again, newly_again) = mgr.begin_call_session();
        assert_eq!(secret, again, "refreshed invites keep the same room");
        assert!(!newly_again);
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        // A rollback for a different room is a no-op.
        rt.block_on(mgr.rollback_call_session([0u8; 32]));
        assert_eq!(mgr.active_call_secret(), Some(secret));
        rt.block_on(mgr.rollback_call_session(secret));
        assert_eq!(mgr.active_call_secret(), None, "gate never stays open on error");
        assert_eq!(mgr.available_mesh_dial_permits(), MAX_CONCURRENT_MESH_DIALS);
    }

    #[tokio::test]
    async fn inbound_keyframe_requests_are_rate_limited_per_peer() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (mgr_a, _mgr_b, endpoint_a, endpoint_b, router_a, _peer_id) =
            connected_call_pair(event_tx_a, event_tx_b).await;
        let b_id = endpoint_b.id().to_string();
        assert!(mgr_a.request_peer_keyframe(&b_id, VideoLayerRequest::High).await);
        assert!(!mgr_a.request_peer_keyframe(&b_id, VideoLayerRequest::High).await);
        assert!(!mgr_a.request_peer_keyframe(&b_id, VideoLayerRequest::None).await);
        tokio::time::sleep(Duration::from_millis(KEYFRAME_REQUEST_MIN_INTERVAL_MS + 50)).await;
        assert!(mgr_a.request_peer_keyframe(&b_id, VideoLayerRequest::Low).await);
        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn liveness_keeps_a_closed_peer_reconnecting_and_retries_after_short_backoff() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (_mgr_a, mgr_b, endpoint_a, endpoint_b, router_a, a_id) =
            connected_call_pair(event_tx_a, event_tx_b).await;
        // B's cached ticket for A can't be redialed (it names another node),
        // so every redial fails before dialing and B's entry is left
        // Reconnecting on a closed connection.
        let unusable = serialize_endpoint_addr(
            EndpointAddr::new(test_public_key()).with_relay_url(node::RELAY_URL_PARSED.clone()),
        );
        mgr_b.upsert_peer_ticket(&a_id, &unusable).await;
        let connection = mgr_b.peers.lock().await.get(&a_id).unwrap().connection.clone();
        connection.close(0u32.into(), b"test path drop");

        timeout(Duration::from_secs(20), async {
            loop {
                let failed = mgr_b
                    .peer_tickets
                    .lock()
                    .await
                    .get(&a_id)
                    .is_some_and(|t| t.dial_failures > 0);
                if failed && !mgr_b.call_connecting.lock().unwrap().contains(&a_id) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("first redial should fail");
        {
            let peers = mgr_b.peers.lock().await;
            let peer = peers.get(&a_id).expect("entry kept for the reconnect ladder");
            assert_eq!(peer.connection_status, PeerConnectionKind::Reconnecting);
            assert!(peer.connection.close_reason().is_some());
        }

        // Activity was recent, but the connection is closed: liveness must
        // NOT flip it back to Connected.
        mgr_b.maintain_peer_liveness().await;
        let attempted_before = {
            let peers = mgr_b.peers.lock().await;
            let peer = peers.get(&a_id).unwrap();
            assert_eq!(peer.connection_status, PeerConnectionKind::Reconnecting);
            peer.reconnect_attempted_ms.load(Ordering::Relaxed)
        };

        // After the short backoff (not RECONNECT_AFTER_MS of silence) the
        // ladder redials.
        let past = ConnectionManager::current_timestamp_ms() - CLOSED_RECONNECT_RETRY_AFTER_MS - 1_000;
        mgr_b
            .peers
            .lock()
            .await
            .get(&a_id)
            .unwrap()
            .reconnect_attempted_ms
            .store(past, Ordering::Relaxed);
        if let Some(record) = mgr_b.peer_tickets.lock().await.get_mut(&a_id) {
            record.last_dial_failed_ms = Some(past);
        }
        mgr_b.maintain_peer_liveness().await;
        let attempted_after = mgr_b
            .peers
            .lock()
            .await
            .get(&a_id)
            .unwrap()
            .reconnect_attempted_ms
            .load(Ordering::Relaxed);
        assert!(attempted_after > past && attempted_after >= attempted_before);
        assert_eq!(
            mgr_b.peers.lock().await.get(&a_id).unwrap().connection_status,
            PeerConnectionKind::Reconnecting
        );

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn blocked_peer_dm_connection_is_refused_and_unknown_texts_are_requests() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a.clone(), audio_tx_a, video_tx_a));
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b, audio_tx_b, video_tx_b);
        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());
        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();
        wait_for_relay_addr(&endpoint_a).await;
        let a_id = endpoint_a.id().to_string();
        let b_id = endpoint_b.id().to_string();
        let mut rx_a = event_tx_a.subscribe();

        // Unknown sender: text is persisted as a message request; a call
        // invite is ignored.
        mgr_b
            .send_dm(&a_id, &DmMessage::CallInvite { ticket: "t".into() })
            .await
            .unwrap();
        mgr_b
            .send_dm(
                &a_id,
                &DmMessage::Text {
                    content: "hello stranger".into(),
                    timestamp: 1,
                    id: Some("req-1".into()),
                    reply_to_id: None,
                    reply_preview: None,
                },
            )
            .await
            .unwrap();
        let received = timeout(Duration::from_secs(10), async {
            loop {
                match rx_a.recv().await {
                    Ok(Event::CallInviteReceived { .. }) => panic!("non-contact invite must be ignored"),
                    Ok(Event::DmReceived {
                        is_request, stored, ..
                    }) => break (is_request, stored),
                    _ => {}
                }
            }
        })
        .await
        .expect("request delivered");
        assert!(received.0, "isRequest");
        assert_eq!(received.1.unwrap().id, "req-1");
        let convs = mgr_a.storage().list_conversations().unwrap();
        assert!(convs[0].is_request);

        // Blocked: the DM connection is refused outright.
        mgr_a.storage().set_contact_blocked(&b_id, true).unwrap();
        mgr_b.disconnect_dm(&a_id).await;
        let addr_a = iroh::EndpointAddr::new(endpoint_a.id())
            .with_relay_url(node::RELAY_URL_PARSED.clone());
        let conn = endpoint_b.connect(addr_a, node::NAFAQ_DM_ALPN).await.unwrap();
        let reason = timeout(Duration::from_secs(10), conn.closed()).await.unwrap();
        match reason {
            ConnectionError::ApplicationClosed(close) => assert_eq!(close.reason.as_ref(), b"blocked"),
            other => panic!("unexpected close {other:?}"),
        }

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }

    #[tokio::test]
    async fn outbox_queues_offline_texts_and_flushes_when_the_peer_is_reachable() {
        let _net = crate::test_support::network_permit().await;
        let (event_tx_a, _) = broadcast::channel::<Event>(64);
        let (audio_tx_a, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_a, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_a = Arc::new(test_manager(event_tx_a.clone(), audio_tx_a, video_tx_a));
        let (event_tx_b, _) = broadcast::channel::<Event>(64);
        let (audio_tx_b, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx_b, _) = broadcast::channel::<VideoPacket>(8);
        let mgr_b = test_manager(event_tx_b.clone(), audio_tx_b, video_tx_b);
        let endpoint_a = node::create_test_endpoint().await.unwrap();
        let endpoint_b = node::create_test_endpoint().await.unwrap();
        mgr_a.set_endpoint(endpoint_a.clone());
        mgr_b.set_endpoint(endpoint_b.clone());
        let a_id = endpoint_a.id().to_string();
        let b_id = endpoint_b.id().to_string();
        trust(&mgr_a, &b_id);
        trust(&mgr_b, &a_id);
        let mut rx_b = event_tx_b.subscribe();

        // A is not accepting DMs yet: B's text is persisted and queued.
        let row = mgr_b
            .persist_outgoing_text(&a_id, "while you were away", None, None, None)
            .unwrap();
        assert_eq!(row.status, "sending");
        assert!(mgr_b.deliver_stored_text(&row).await.is_err());
        assert_eq!(mgr_b.storage().get_dm_message(&row.id).unwrap().unwrap().status, "queued");
        timeout(Duration::from_secs(1), async {
            loop {
                if let Ok(Event::DmStatusChanged { id, status, .. }) = rx_b.recv().await {
                    if id == row.id && status == "queued" {
                        break;
                    }
                }
            }
        })
        .await
        .expect("queued status emitted");

        // A comes online; the flush delivers it and A's ack marks it delivered.
        let router_a = Router::builder(endpoint_a.clone())
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr_a.clone()))
            .spawn();
        wait_for_relay_addr(&endpoint_a).await;
        let mut rx_a = event_tx_a.subscribe();
        mgr_b.flush_outbox(&a_id).await;
        timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(Event::DmReceived {
                    message: DmMessage::Text { content, .. },
                    is_request,
                    ..
                }) = rx_a.recv().await
                {
                    assert!(!is_request, "B is a contact");
                    if content == "while you were away" {
                        break;
                    }
                }
            }
        })
        .await
        .expect("queued text delivered after flush");
        timeout(Duration::from_secs(10), async {
            loop {
                let status = mgr_b.storage().get_dm_message(&row.id).unwrap().unwrap().status;
                if status == "delivered" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("ack marks the message delivered");
        assert!(mgr_b.storage().list_pending_outbox(Some(&a_id)).unwrap().is_empty());
        assert_eq!(mgr_a.storage().list_dm_messages(&b_id, 10, None, None).unwrap().len(), 1);

        router_a.shutdown().await.ok();
        endpoint_b.close().await;
        endpoint_a.close().await;
    }
}
