//! Direct-message connections: dedicated DM connections (and DM streams
//! riding a call connection), their arbitration, dispatch and sending.

use super::*;

pub(super) const DM_DIAL_TIMEOUT: Duration = Duration::from_secs(12);
pub(super) const DM_DUPLICATE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const DM_CONNECT_WAIT_TIMEOUT: Duration = Duration::from_secs(21);
/// A single DM frame write must complete in this long or the peer's flow
/// control window is stuck (e.g. it stopped reading). Without this,
/// `write_all` blocks forever and the frontend's message sits "sending"
/// indefinitely instead of surfacing a failure.
pub(super) const DM_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Longest DM text we persist; the sender enforces the same cap.
pub(super) const MAX_DM_TEXT_BYTES: usize = 64 * 1024;
/// Cap on a peer-supplied rejection reason echoed to the frontend.
const MAX_FILE_REJECT_REASON_CHARS: usize = 200;
/// Per-contact bound on announcing a relay switch (includes dialing).
const RELAY_UPDATE_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) fn voice_extension_for_mime(mime: &str) -> &'static str {
    let base = mime.split(';').next().unwrap_or(mime).trim().to_ascii_lowercase();
    match base.as_str() {
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/mp4" | "audio/m4a" | "audio/aac" => "m4a",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        _ => "webm",
    }
}

pub(crate) fn voice_mime_for_extension(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("ogg") | Some("opus") => "audio/ogg",
        Some("m4a") | Some("mp4") | Some("aac") => "audio/mp4",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        _ => "audio/webm",
    }
}

/// Where a peer stands with us, from the SQLite contacts table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerTrust {
    Trusted,
    Blocked,
    /// Not a contact: texts become message requests; call invites and file
    /// offers are ignored.
    Unknown,
}

/// Call-signaling variants (CallInvite/CallDecline/CallCancel) are handled
/// before generic DM processing. Returns `true` if the message was handled.
///
/// CallDecline additionally closes our call session when it answers our
/// outstanding invite and nobody joined: our ticket must stop accepting
/// inbound call dials (see `setup_connection`'s gate) even though no call
/// peer was ever established to disconnect.
pub(super) async fn handle_call_signal(
    manager: &ConnectionManager,
    dm_msg: &DmMessage,
    peer_id: &str,
) -> bool {
    match dm_msg {
        DmMessage::CallInvite { ticket } => {
            manager.event_tx.send(Event::CallInviteReceived {
                peer_id: peer_id.to_string(),
                ticket: ticket.clone(),
            });
            true
        }
        DmMessage::CallDecline => {
            let was_invited = manager.handle_call_decline(peer_id).await;
            if was_invited && manager.peer_trust(peer_id) == PeerTrust::Trusted {
                let _ = manager.storage.insert_call_history(&crate::storage::CallHistoryEntry {
                    id: uuid::Uuid::new_v4().to_string(),
                    peer_id: peer_id.to_string(),
                    direction: "out".into(),
                    status: "declined".into(),
                    video: false,
                    duration_secs: 0,
                    timestamp: crate::storage::Storage::now_ms(),
                });
            }
            manager.event_tx.send(Event::CallDeclineReceived {
                peer_id: peer_id.to_string(),
            });
            true
        }
        DmMessage::CallCancel => {
            if manager.peer_trust(peer_id) == PeerTrust::Trusted {
                let _ = manager.storage.insert_call_history(&crate::storage::CallHistoryEntry {
                    id: uuid::Uuid::new_v4().to_string(),
                    peer_id: peer_id.to_string(),
                    direction: "in".into(),
                    status: "missed".into(),
                    video: false,
                    duration_secs: 0,
                    timestamp: crate::storage::Storage::now_ms(),
                });
            }
            manager.event_tx.send(Event::CallCancelReceived {
                peer_id: peer_id.to_string(),
            });
            true
        }
        _ => false,
    }
}

/// Shared DM frame dispatch — used by both the dedicated DM connection reader
/// (`run_dm_reader`) and the DM stream multiplexed onto a call connection
/// (`handle_bi_stream`), so trust, persistence, call-signal, ack and dedup
/// handling are identical on both paths.
pub(super) async fn handle_dm_frame_payload(manager: &ConnectionManager, data: &[u8], peer_id: &str) {
    let Ok(dm_msg) = serde_json::from_slice::<DmMessage>(data) else {
        // Malformed frame, or a variant this build doesn't know about (e.g.
        // a newer peer's message, or a legacy chunked file frame) — drop just
        // this frame, keep reading.
        return;
    };
    let trust = manager.peer_trust(peer_id);
    if trust == PeerTrust::Blocked {
        return;
    }
    match &dm_msg {
        DmMessage::Heartbeat => return,
        DmMessage::Ack { id } => {
            manager.mark_outgoing_delivered(peer_id, id);
            manager.event_tx.send(Event::DmAckReceived {
                peer_id: peer_id.to_string(),
                id: id.clone(),
            });
            return;
        }
        DmMessage::FileAck { id } => {
            manager.handle_file_ack(peer_id, id);
            return;
        }
        DmMessage::FileReject { id, reason } => {
            manager.handle_file_reject(peer_id, id, reason);
            return;
        }
        DmMessage::RelayUpdate { relay_url } => {
            // Only contacts may redirect where we dial them.
            if trust == PeerTrust::Trusted {
                manager.handle_relay_update(peer_id, relay_url).await;
            }
            return;
        }
        DmMessage::CallInvite { .. }
        | DmMessage::CallDecline
        | DmMessage::CallCancel
        | DmMessage::FileOffer { .. }
        | DmMessage::VoiceNote { .. }
        | DmMessage::GroupInvite { .. }
        | DmMessage::GroupText { .. }
        | DmMessage::GroupLeave { .. }
            if trust != PeerTrust::Trusted =>
        {
            tracing::info!("Ignoring call/file/voice/group frame from non-contact {peer_id}");
            return;
        }
        DmMessage::FileOffer {
            id,
            name,
            size,
            hash,
        } => {
            manager.handle_file_offer(peer_id, id, name, *size, hash).await;
            return;
        }
        DmMessage::VoiceNote {
            id,
            hash,
            mime,
            size,
            duration_ms,
            data_base64,
            ..
        } => {
            manager.handle_voice_note(
                peer_id,
                id,
                hash,
                mime,
                *size,
                *duration_ms,
                data_base64.as_deref(),
                dm_msg.clone(),
            );
            return;
        }
        DmMessage::GroupInvite {
            room_id,
            room_name,
            members,
            timestamp,
        } => {
            manager
                .handle_group_invite(peer_id, room_id, room_name, members, *timestamp)
                .await;
            return;
        }
        DmMessage::GroupText {
            id,
            room_id,
            content,
            reply_to_id,
            timestamp,
        } => {
            manager
                .handle_group_text(peer_id, id, room_id, content, reply_to_id.clone(), *timestamp)
                .await;
            return;
        }
        DmMessage::GroupLeave { room_id, .. } => {
            manager.handle_group_leave(peer_id, room_id).await;
            return;
        }
        _ => {}
    }
    if handle_call_signal(manager, &dm_msg, peer_id).await {
        return;
    }
    let DmMessage::Text {
        content,
        timestamp: _,
        id,
        reply_to_id,
        reply_preview,
    } = &dm_msg
    else {
        return;
    };
    if content.len() > MAX_DM_TEXT_BYTES {
        tracing::warn!("Dropping oversized DM text from {peer_id}");
        return;
    }

    // Fast path: if already recorded in recent_dm_ids (meaning it was already
    // persisted to SQLite), re-ack and skip re-inserting or re-emitting.
    if let Some(id) = id {
        if manager.is_duplicate_dm_id(peer_id, id).await {
            let ack = DmMessage::Ack { id: id.clone() };
            if let Err(e) = manager.send_dm_frame_strict(peer_id, &ack).await {
                tracing::debug!("Failed to re-ack duplicate DM {id} to {peer_id}: {e}");
            }
            return;
        }
    }

    let is_request = trust == PeerTrust::Unknown;
    let clean_reply_to = reply_to_id
        .as_ref()
        .filter(|r| crate::blobs::is_valid_transfer_id(r))
        .cloned();
    let clean_reply_preview = reply_preview
        .as_ref()
        .map(|p| p.chars().take(200).collect::<String>());
    let row = crate::storage::StoredDmMessage {
        id: id
            .clone()
            .filter(|id| crate::blobs::is_valid_transfer_id(id))
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        peer_id: peer_id.to_string(),
        direction: "in".into(),
        kind: "text".into(),
        content: content.clone(),
        file_name: None,
        file_size: None,
        file_hash: None,
        local_path: None,
        status: "delivered".into(),
        fail_reason: None,
        timestamp: crate::storage::Storage::now_ms(),
        is_read: false,
        is_request,
        reply_to_id: clean_reply_to,
        reply_preview: clean_reply_preview,
        voice_duration_ms: None,
    };

    // Persist to SQLite BEFORE recording in recent_dm_ids or sending Ack:
    // if persistence fails, we must NOT acknowledge delivery.
    let inserted = match manager.storage.insert_dm_message(&row) {
        Ok(inserted) => inserted,
        Err(e) => {
            tracing::warn!("Failed to persist DM from {peer_id}: {e}");
            return;
        }
    };

    if let Some(id) = id {
        manager.record_and_check_duplicate_dm_id(peer_id, id).await;
        let ack = DmMessage::Ack { id: id.clone() };
        if let Err(e) = manager.send_dm_frame_strict(peer_id, &ack).await {
            tracing::debug!("Failed to ack DM {id} to {peer_id}: {e}");
        }
    }

    if !inserted {
        // Already stored (redelivery after a restart wiped the in-memory
        // dedup set): don't surface it twice.
        return;
    }

    manager.event_tx.send(Event::DmReceived {
        peer_id: peer_id.to_string(),
        message: dm_msg,
        is_request,
        stored: Some(row),
    });
}

pub(super) async fn drain_duplicate_dm_frame_once(
    recv: &mut iroh::endpoint::RecvStream,
    peer_id: &str,
    manager: &ConnectionManager,
) {
    match tokio::time::timeout(
        DM_DUPLICATE_DRAIN_TIMEOUT,
        crate::messages::read_framed(recv, MAX_DM_FRAME_BYTES),
    )
    .await
    {
        Ok(Ok(Some(data))) => {
            handle_dm_frame_payload(manager, &data, peer_id).await;
        }
        Ok(Ok(None)) => {}
        Ok(Err(error)) => {
            tracing::debug!("Duplicate DM drain read failed for {peer_id}: {error}");
        }
        Err(_) => {
            tracing::debug!("Duplicate DM drain timed out for {peer_id}");
        }
    }
}

/// Shared DM stream reader loop. Used by both connect_dm and
/// setup_dm_connection.
pub(super) async fn run_dm_reader(
    recv: &mut iroh::endpoint::RecvStream,
    peer_id: &str,
    manager: &ConnectionManager,
) {
    while let Ok(Some(data)) = crate::messages::read_framed(recv, MAX_DM_FRAME_BYTES).await {
        handle_dm_frame_payload(manager, &data, peer_id).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DmConnectionOwnership {
    Dedicated,
    SharedCall,
}

/// Outcome of offering a DM connection or stream for registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DmDecision {
    /// The candidate is (or may become) the peer's DM path.
    Store,
    /// An existing path wins; read one frame the remote may already have
    /// sent on the candidate so it isn't lost, then close it.
    DrainDuplicate,
    /// An existing path wins; close the candidate without reading.
    CloseDuplicate,
    /// The same, healthy connection presented an extra DM stream: drain one
    /// frame and stop just that stream — the connection stays up.
    StopDuplicateStream,
}

/// How a DM candidate on a new connection relates to a live existing entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DmArbitration {
    /// Same direction as the existing entry: the initiator re-dialed, which it
    /// only does once it considers the old path dead (e.g. its
    /// CONNECTION_CLOSE was lost). Newest wins; the old connection is closed.
    Redial,
    /// Crossed simultaneous dial and the candidate wins the tiebreak. The old
    /// connection's stream is finished gracefully: the remote resolves the
    /// same tiebreak the other way round.
    CandidateWins,
    /// Crossed simultaneous dial and the existing entry wins the tiebreak.
    ExistingWins,
    /// Our own id is unknown (endpoint not set yet), so the tiebreak can't be
    /// evaluated: keep what we have.
    Undecidable,
}

pub(super) fn arbitrate_dm_candidate(
    local_node_id: Option<&str>,
    remote_peer_id: &str,
    existing_direction: ConnectionDirection,
    candidate_direction: ConnectionDirection,
) -> DmArbitration {
    if existing_direction == candidate_direction {
        return DmArbitration::Redial;
    }
    match local_node_id {
        Some(local_id)
            if should_replace_connection(
                local_id,
                remote_peer_id,
                existing_direction,
                candidate_direction,
            ) =>
        {
            DmArbitration::CandidateWins
        }
        Some(_) => DmArbitration::ExistingWins,
        None => DmArbitration::Undecidable,
    }
}

pub(super) struct DmPeerConnection {
    pub(super) connection: Connection,
    pub(super) direction: ConnectionDirection,
    pub(super) dm_send: Arc<Mutex<Option<SendStream>>>,
    /// Mirrors `dm_send.is_some()`, readable without the slot lock (which a
    /// writer may hold for up to `DM_WRITE_TIMEOUT`).
    pub(super) dm_send_attached: Arc<AtomicBool>,
    pub(super) ownership: DmConnectionOwnership,
    pub(super) established_at: std::time::Instant,
}

impl DmPeerConnection {
    pub(super) fn close_if_owned(&self, reason: &'static [u8]) {
        if self.ownership == DmConnectionOwnership::Dedicated {
            self.connection.close(0u32.into(), reason);
        }
    }

    pub(super) async fn finish_send_stream(&self) {
        self.dm_send_attached.store(false, Ordering::Release);
        let mut guard = self.dm_send.lock().await;
        if let Some(mut send) = guard.take() {
            let _ = send.finish();
        }
    }
}

pub(super) const RECENT_DM_IDS_CAPACITY: usize = 256;
/// Peers tracked in `RecentDmIds`; the least recently active is evicted, so
/// many distinct senders can't grow the map without bound.
pub(super) const RECENT_DM_PEERS_CAPACITY: usize = 256;

#[derive(Default)]
pub(super) struct RecentIds {
    order: VecDeque<String>,
    set: HashSet<String>,
    /// `RecentDmIds::clock` value at this peer's last message.
    last_used: u64,
}

/// Per-peer recent DM ids, bounded both per peer and in number of peers.
#[derive(Default)]
pub(super) struct RecentDmIds {
    pub(super) peers: HashMap<String, RecentIds>,
    pub(super) clock: u64,
}

impl RecentDmIds {
    /// Returns true if `id` was already seen from `peer_id` without inserting it.
    pub(super) fn contains(&self, peer_id: &str, id: &str) -> bool {
        self.peers
            .get(peer_id)
            .is_some_and(|ids| ids.set.contains(id))
    }

    /// Returns true if `id` was already seen from `peer_id`, otherwise records it.
    pub(super) fn check_and_insert(&mut self, peer_id: &str, id: &str) -> bool {
        self.clock += 1;
        if !self.peers.contains_key(peer_id) && self.peers.len() >= RECENT_DM_PEERS_CAPACITY {
            if let Some(lru) = self
                .peers
                .iter()
                .min_by_key(|(_, ids)| ids.last_used)
                .map(|(peer, _)| peer.clone())
            {
                self.peers.remove(&lru);
            }
        }
        let ids = self.peers.entry(peer_id.to_string()).or_default();
        ids.last_used = self.clock;
        ids.check_and_insert(id)
    }
}

impl RecentIds {
    /// Returns true if `id` was already seen, otherwise records it.
    pub(super) fn check_and_insert(&mut self, id: &str) -> bool {
        if self.set.contains(id) {
            return true;
        }
        self.set.insert(id.to_string());
        self.order.push_back(id.to_string());
        if self.order.len() > RECENT_DM_IDS_CAPACITY {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
        false
    }
}

impl ConnectionManager {
    /// Trust state of `peer_id` (canonical id) from the contacts table.
    pub fn peer_trust(&self, peer_id: &str) -> PeerTrust {
        match self.storage.get_contact_trust(peer_id) {
            Ok(Some(crate::storage::ContactTrust::Trusted)) => PeerTrust::Trusted,
            Ok(Some(crate::storage::ContactTrust::Blocked)) => PeerTrust::Blocked,
            Ok(None) => PeerTrust::Unknown,
            Err(e) => {
                tracing::warn!("contact trust lookup failed for {peer_id}: {e}");
                PeerTrust::Unknown
            }
        }
    }

    /// Checks if `id` was already seen for `peer_id` without inserting it.
    pub(super) async fn is_duplicate_dm_id(&self, peer_id: &str, id: &str) -> bool {
        self.recent_dm_ids.lock().await.contains(peer_id, id)
    }

    /// Records `id` as seen for `peer_id` and returns whether it was already
    /// present (i.e. this is a duplicate delivery).
    pub(super) async fn record_and_check_duplicate_dm_id(&self, peer_id: &str, id: &str) -> bool {
        self.recent_dm_ids
            .lock()
            .await
            .check_and_insert(peer_id, id)
    }

    /// True if the existing DM entry for `peer_id` pre-dates the most recent
    /// gossip NeighborUp signal for that peer. Indicates the entry is stale —
    /// QUIC's idle timeout hasn't fired yet on a connection whose remote half
    /// is already gone, but presence already told us the peer rebooted.
    pub(super) async fn dm_entry_predates_recent_rejoin(&self, peer_id: &str) -> bool {
        let entry_established = {
            let dm_peers = self.dm_peers.lock().await;
            dm_peers.get(peer_id).map(|p| p.established_at)
        };
        let Some(established_at) = entry_established else {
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

    #[cfg(test)]
    pub(super) async fn reserve_dm_connecting(&self, peer_id: &str) -> bool {
        self.dm_connecting
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(peer_id.to_string())
    }

    pub(super) fn reserve_dm_connecting_guard(
        &self,
        peer_id: &str,
    ) -> Option<ConnectingReservation> {
        ConnectingReservation::try_reserve(
            self.dm_connecting.clone(),
            peer_id,
            Some(self.dm_connect_done.clone()),
        )
    }

    #[cfg(test)]
    pub(super) async fn clear_dm_connecting(&self, peer_id: &str) {
        self.dm_connecting
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(peer_id);
    }

    pub(super) fn dm_connect_in_progress(&self, peer_id: &str) -> bool {
        self.dm_connecting
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains(peer_id)
    }

    /// Evicts `peer_id`'s DM entry if it can no longer carry frames: its
    /// connection is closed (the closed() cleanup task may not have fired
    /// yet) or its send slot is empty (the stream was reset after a write
    /// timeout, or finished). Such an entry must never take part in
    /// arbitration — a live candidate could lose to it, leaving every later
    /// send failing with "stream is unavailable". The single rule shared by
    /// the inbound (`dm_connection_handling`) and store paths. An entry on
    /// `keep_connection_id` is left alone: that is the same connection
    /// re-presenting its stream (`reattach_dm_send_stream`). Returns whether
    /// an entry was evicted.
    pub(super) async fn evict_stale_dm_entry(
        &self,
        peer_id: &str,
        keep_connection_id: Option<usize>,
    ) -> bool {
        let probe = {
            let dm_peers = self.dm_peers.lock().await;
            dm_peers.get(peer_id).map(|existing| {
                (
                    existing.connection.stable_id(),
                    existing.connection.close_reason().is_some(),
                    existing.dm_send_attached.load(Ordering::Acquire),
                )
            })
        };
        let Some((connection_id, conn_closed, attached)) = probe else {
            return false;
        };
        if keep_connection_id == Some(connection_id) {
            return false;
        }
        if !conn_closed && attached {
            return false;
        }
        self.cleanup_dm(peer_id, Some(b"stale_dm_connection"), Some(connection_id))
            .await
    }

    pub(super) async fn dm_connection_handling(
        &self,
        peer_id: &str,
        direction: ConnectionDirection,
    ) -> DmDecision {
        let local_node_id = self.local_node_id().await;

        if self.evict_stale_dm_entry(peer_id, None).await {
            return DmDecision::Store;
        }
        let existing_direction = {
            let dm_peers = self.dm_peers.lock().await;
            dm_peers.get(peer_id).map(|existing| existing.direction)
        };
        let Some(existing_direction) = existing_direction else {
            return DmDecision::Store;
        };

        // NeighborUp is stale-DM evidence only when it is newer than the stored
        // entry. Initial blank-state presence is also recent, so it must not
        // bypass crossed-dial arbitration.
        if matches!(direction, ConnectionDirection::Inbound)
            && self.dm_entry_predates_recent_rejoin(peer_id).await
        {
            self.cleanup_dm(peer_id, Some(b"peer_rejoined_gossip"), None)
                .await;
            return DmDecision::Store;
        }

        match arbitrate_dm_candidate(
            local_node_id.as_deref(),
            peer_id,
            existing_direction,
            direction,
        ) {
            DmArbitration::Redial => {
                // Rejecting it would strand both sides until the QUIC idle
                // timeout.
                self.cleanup_dm(peer_id, Some(b"superseded_by_redial"), None)
                    .await;
                DmDecision::Store
            }
            DmArbitration::CandidateWins => DmDecision::Store,
            DmArbitration::ExistingWins => DmDecision::DrainDuplicate,
            DmArbitration::Undecidable => DmDecision::CloseDuplicate,
        }
    }

    pub(super) async fn store_dm_peer_connection(
        &self,
        peer_id: &str,
        connection: Connection,
        direction: ConnectionDirection,
        dm_send: SendStream,
    ) -> DmDecision {
        self.store_dm_peer_connection_with_ownership(
            peer_id,
            connection,
            direction,
            dm_send,
            DmConnectionOwnership::Dedicated,
        )
        .await
    }

    pub(super) async fn register_dm_stream_on_call_connection(
        &self,
        peer_id: &str,
        connection: Connection,
        direction: ConnectionDirection,
        dm_send: SendStream,
    ) -> DmDecision {
        self.store_dm_peer_connection_with_ownership(
            peer_id,
            connection,
            direction,
            dm_send,
            DmConnectionOwnership::SharedCall,
        )
        .await
    }

    /// Puts a re-presented DM stream's send half into the existing entry's
    /// slot for the same connection. Returns `StopDuplicateStream` if the
    /// slot is still occupied (the connection is healthy; only the extra
    /// stream goes), and `CloseDuplicate` if the entry was cleaned up while
    /// no map lock was held (the stream would otherwise be stranded on an
    /// orphaned slot, silently dropping DMs).
    pub(super) async fn reattach_dm_send_stream(
        &self,
        peer_id: &str,
        existing_send: Arc<Mutex<Option<SendStream>>>,
        existing_attached: Arc<AtomicBool>,
        new_send: Option<SendStream>,
    ) -> DmDecision {
        {
            let mut slot = existing_send.lock().await;
            if slot.is_some() {
                return DmDecision::StopDuplicateStream;
            }
            existing_attached.store(new_send.is_some(), Ordering::Release);
            *slot = new_send;
        }
        let still_registered = self
            .dm_peers
            .lock()
            .await
            .get(peer_id)
            .is_some_and(|entry| Arc::ptr_eq(&entry.dm_send, &existing_send));
        if !still_registered {
            existing_attached.store(false, Ordering::Release);
            if let Some(mut send) = existing_send.lock().await.take() {
                let _ = send.finish();
            }
            return DmDecision::CloseDuplicate;
        }
        self.dm_connect_done.notify_waiters();
        DmDecision::Store
    }

    pub(super) async fn store_dm_peer_connection_with_ownership(
        &self,
        peer_id: &str,
        connection: Connection,
        direction: ConnectionDirection,
        dm_send: SendStream,
        ownership: DmConnectionOwnership,
    ) -> DmDecision {
        // Same rule as dm_connection_handling (the outbound connect_dm and
        // call-connection paths come straight here).
        self.evict_stale_dm_entry(peer_id, Some(connection.stable_id()))
            .await;

        let dm_send = Arc::new(Mutex::new(Some(dm_send)));
        let dm_peer = DmPeerConnection {
            connection: connection.clone(),
            direction,
            dm_send: dm_send.clone(),
            dm_send_attached: Arc::new(AtomicBool::new(true)),
            ownership,
            established_at: std::time::Instant::now(),
        };

        let mut close_replaced_connection = true;
        let mut close_ignored_candidate = true;

        let old_dm_peer = {
            let local_node_id = self.local_node_id().await;
            let mut dm_peers = self.dm_peers.lock().await;
            if let Some(existing) = dm_peers
                .get(peer_id)
                .filter(|existing| existing.connection.stable_id() == connection.stable_id())
            {
                if ownership == DmConnectionOwnership::SharedCall {
                    return DmDecision::CloseDuplicate;
                }
                // Same underlying QUIC connection re-presented its DM stream.
                // Never await a dm_send lock while holding dm_peers (a writer
                // may hold it for up to DM_WRITE_TIMEOUT, stalling every DM
                // path): clone the slot, release the map, then lock it.
                let existing_send = existing.dm_send.clone();
                let existing_attached = existing.dm_send_attached.clone();
                drop(dm_peers);
                let new_send = dm_send.lock().await.take();
                return self
                    .reattach_dm_send_stream(peer_id, existing_send, existing_attached, new_send)
                    .await;
            }
            let arbitration = dm_peers.get(peer_id).map(|existing| {
                arbitrate_dm_candidate(
                    local_node_id.as_deref(),
                    peer_id,
                    existing.direction,
                    direction,
                )
            });
            let should_insert = match arbitration {
                None | Some(DmArbitration::Redial) => true,
                Some(DmArbitration::CandidateWins) => {
                    close_replaced_connection = false;
                    true
                }
                Some(DmArbitration::ExistingWins) => {
                    close_ignored_candidate = false;
                    false
                }
                Some(DmArbitration::Undecidable) => false,
            };

            if !should_insert {
                drop(dm_peers);
                tracing::info!(
                    "Ignoring duplicate {direction:?} DM stream for peer {peer_id}; existing connection wins"
                );
                if close_ignored_candidate {
                    dm_peer.close_if_owned(b"duplicate_dm_connection");
                    return DmDecision::CloseDuplicate;
                }
                return match ownership {
                    DmConnectionOwnership::Dedicated => DmDecision::DrainDuplicate,
                    DmConnectionOwnership::SharedCall => DmDecision::CloseDuplicate,
                };
            }

            dm_peers.insert(peer_id.to_string(), dm_peer)
        };

        if let Some(old_dm_peer) = old_dm_peer {
            if close_replaced_connection {
                old_dm_peer.close_if_owned(b"replaced_dm_connection");
            } else {
                old_dm_peer.finish_send_stream().await;
            }
        }

        self.event_tx.send(Event::DmConnected {
            peer_id: peer_id.to_string(),
        });
        self.dm_connect_done.notify_waiters();
        DmDecision::Store
    }

    /// Remove a DM entry, optionally only if it still belongs to
    /// `connection_id`, closing it with `close_reason` if we own it. Returns
    /// whether an entry was removed.
    pub(super) async fn cleanup_dm(
        &self,
        peer_id: &str,
        close_reason: Option<&'static [u8]>,
        connection_id: Option<usize>,
    ) -> bool {
        let removed = {
            let mut dm_peers = self.dm_peers.lock().await;
            let should_remove = dm_peers.get(peer_id).is_some_and(|peer| {
                connection_id.is_none_or(|id| peer.connection.stable_id() == id)
            });
            if should_remove {
                dm_peers.remove(peer_id)
            } else {
                None
            }
        };

        let Some(dm_peer) = removed else {
            return false;
        };

        if let Some(reason) = close_reason {
            dm_peer.close_if_owned(reason);
        }

        self.event_tx.send(Event::DmDisconnected {
            peer_id: peer_id.to_string(),
        });
        true
    }

    pub async fn handle_incoming_dm(&self, connection: Connection) -> Result<()> {
        let peer_id = connection.remote_id().to_string();
        if self.peer_trust(&peer_id) == PeerTrust::Blocked {
            tracing::info!("Refusing DM connection from blocked peer {peer_id}");
            connection.close(0u32.into(), b"blocked");
            return Ok(());
        }
        tracing::info!("Setting up incoming DM connection from {peer_id}");
        self.setup_dm_connection(peer_id, connection, ConnectionDirection::Inbound)
            .await
    }

    pub(super) async fn setup_dm_connection(
        &self,
        peer_id: String,
        connection: Connection,
        direction: ConnectionDirection,
    ) -> Result<()> {
        let connection_handling = self.dm_connection_handling(&peer_id, direction).await;
        match connection_handling {
            DmDecision::Store => {}
            DmDecision::DrainDuplicate => {
                tracing::info!(
                    "Draining duplicate {direction:?} DM connection for peer {peer_id}; existing connection wins"
                );
                let manager = self.clone();
                tokio::spawn(async move {
                    match tokio::time::timeout(DM_DUPLICATE_DRAIN_TIMEOUT, connection.accept_bi())
                        .await
                    {
                        Ok(Ok((_send, mut recv))) => {
                            let mut type_buf = [0u8; 1];
                            let typed = tokio::time::timeout(
                                DM_DUPLICATE_DRAIN_TIMEOUT,
                                recv.read_exact(&mut type_buf),
                            )
                            .await;
                            if matches!(typed, Ok(Ok(_))) && type_buf[0] == STREAM_DM {
                                drain_duplicate_dm_frame_once(&mut recv, &peer_id, &manager).await;
                            }
                        }
                        Ok(Err(error)) => {
                            tracing::debug!(
                                "Duplicate DM connection drain accept failed for {peer_id}: {error}"
                            );
                        }
                        Err(_) => {
                            tracing::debug!(
                                "Duplicate DM connection drain accept timed out for {peer_id}"
                            );
                        }
                    }
                    connection.close(0u32.into(), b"duplicate_dm_drained");
                });
                return Ok(());
            }
            DmDecision::CloseDuplicate | DmDecision::StopDuplicateStream => {
                tracing::info!(
                    "Closing duplicate {direction:?} DM connection for peer {peer_id}; existing connection wins"
                );
                connection.close(0u32.into(), b"duplicate_dm_connection");
                return Ok(());
            }
        }

        self.spawn_dm_connection_tasks(peer_id, connection, direction, None);

        Ok(())
    }

    /// Spawns the tasks serving a dedicated DM connection: a reader for the
    /// DM stream we opened (`opened_stream`, outbound only), and an accept
    /// loop for peer-opened streams. On an inbound connection the peer's DM
    /// stream is registered as it arrives; on an outbound one we already
    /// registered our own, so a peer-opened DM stream is a duplicate — one
    /// frame is drained and the connection closed. Non-DM streams are
    /// ignored. When the loop ends the connection is closed (if it isn't
    /// already) and its DM entry cleaned up, exactly once.
    pub(super) fn spawn_dm_connection_tasks(
        &self,
        peer_id: String,
        connection: Connection,
        direction: ConnectionDirection,
        opened_stream: Option<RecvStream>,
    ) {
        let accepts_peer_stream = opened_stream.is_none();
        if let Some(mut recv) = opened_stream {
            let manager = self.clone();
            let peer_id = peer_id.clone();
            tokio::spawn(async move {
                run_dm_reader(&mut recv, &peer_id, &manager).await;
            });
        }

        let manager = self.clone();
        tokio::spawn(async move {
            let connection_id = connection.stable_id();
            // Each accepted stream is served in its own task with a bounded
            // type read: one stream that never sends its type byte must not
            // block accepting the next.
            while let Ok((send, mut recv)) = connection.accept_bi().await {
                let manager = manager.clone();
                let peer_id = peer_id.clone();
                let connection = connection.clone();
                tokio::spawn(async move {
                    let mut type_buf = [0u8; 1];
                    match tokio::time::timeout(STREAM_TYPE_READ_TIMEOUT, recv.read_exact(&mut type_buf))
                        .await
                    {
                        Ok(Ok(())) if type_buf[0] == STREAM_DM => {}
                        _ => {
                            let _ = recv.stop(0u32.into());
                            return;
                        }
                    }
                    let decision = if accepts_peer_stream {
                        manager
                            .store_dm_peer_connection(&peer_id, connection.clone(), direction, send)
                            .await
                    } else {
                        // We registered our own stream on this outbound
                        // connection; a peer-opened one is redundant.
                        DmDecision::StopDuplicateStream
                    };
                    match decision {
                        DmDecision::Store => {
                            run_dm_reader(&mut recv, &peer_id, &manager).await;
                        }
                        DmDecision::StopDuplicateStream => {
                            // Extra stream on our live connection: keep the
                            // connection, just retire this stream.
                            drain_duplicate_dm_frame_once(&mut recv, &peer_id, &manager).await;
                            let _ = recv.stop(0u32.into());
                        }
                        DmDecision::DrainDuplicate => {
                            drain_duplicate_dm_frame_once(&mut recv, &peer_id, &manager).await;
                            connection.close(0u32.into(), b"duplicate_dm_drained");
                        }
                        DmDecision::CloseDuplicate => {
                            connection.close(0u32.into(), b"duplicate_dm_connection");
                        }
                    }
                });
            }

            // Connection closed (or we just closed it) — the single cleanup
            // point for this connection's DM entry.
            connection.closed().await;
            manager
                .cleanup_dm(&peer_id, None, Some(connection_id))
                .await;
        });
    }

    pub async fn connect_dm(&self, node_id_str: &str) -> Result<()> {
        if self.dm_peer_connected(node_id_str).await {
            return Ok(());
        }
        let Some(_reservation) = self.reserve_dm_connecting_guard(node_id_str) else {
            if self.dm_peer_connected(node_id_str).await {
                return Ok(());
            }
            anyhow::bail!("DM connection already in progress for peer {node_id_str}");
        };

        let result: Result<()> = async {
            let node_public_key: iroh::PublicKey = node_id_str
                .parse()
                .map_err(|_| anyhow::anyhow!("Invalid node ID: {node_id_str}"))?;
            let addr = iroh::EndpointAddr::new(node_public_key)
                .with_relay_url(crate::relay_config::resolve_peer_relay(&self.storage, node_id_str));

            let endpoint = self
                .endpoint
                .get()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Endpoint not initialized"))?;

            let connection: iroh::endpoint::Connection = match dial_peer_with_timeout(
                &endpoint,
                addr.clone(),
                crate::node::NAFAQ_DM_ALPN,
                DM_DIAL_TIMEOUT,
                "timed out dialing DM peer",
            )
            .await
            {
                Ok(connection) => connection,
                Err(_) => {
                    // One quick retry — same rationale as connect_to_peer_with_ticket.
                    tokio::time::sleep(INITIAL_DIAL_RETRY_BACKOFF).await;
                    dial_peer_with_timeout(
                        &endpoint,
                        addr,
                        crate::node::NAFAQ_DM_ALPN,
                        DM_DIAL_TIMEOUT,
                        "timed out dialing DM peer",
                    )
                    .await?
                }
            };
            let peer_id = connection.remote_id().to_string();

            let (dm_send, mut dm_recv): (iroh::endpoint::SendStream, iroh::endpoint::RecvStream) =
                open_typed_bi_stream(&connection, STREAM_DM, "DM").await?;

            let registration = self
                .store_dm_peer_connection(
                    &peer_id,
                    connection.clone(),
                    ConnectionDirection::Outbound,
                    dm_send,
                )
                .await;
            match registration {
                DmDecision::Store => {}
                DmDecision::DrainDuplicate | DmDecision::StopDuplicateStream => {
                    drain_duplicate_dm_frame_once(&mut dm_recv, &peer_id, self).await;
                    connection.close(0u32.into(), b"duplicate_dm_drained");
                    return Ok(());
                }
                DmDecision::CloseDuplicate => {
                    connection.close(0u32.into(), b"duplicate_dm_connection");
                    return Ok(());
                }
            }

            self.spawn_dm_connection_tasks(
                peer_id,
                connection,
                ConnectionDirection::Outbound,
                Some(dm_recv),
            );

            Ok(())
        }
        .await;

        if result.is_err() && self.dm_peer_connected(node_id_str).await {
            return Ok(());
        }

        result
    }

    pub(super) async fn wait_for_dm_connecting_to_finish(&self, peer_id: &str) -> Result<()> {
        with_timeout(
            DM_CONNECT_WAIT_TIMEOUT,
            format!("timed out waiting for DM connection to peer {peer_id}"),
            async {
                loop {
                    // Arm the notification BEFORE checking the condition so a
                    // state change between check and wait can't be missed.
                    let notified = self.dm_connect_done.notified();
                    if self.dm_peer_connected(peer_id).await
                        || !self.dm_connect_in_progress(peer_id)
                    {
                        return Ok(());
                    }
                    notified.await;
                }
            },
        )
        .await
    }

    pub async fn ensure_dm_connected(&self, peer_id: &str) -> Result<()> {
        loop {
            if self.dm_peer_connected(peer_id).await {
                // Gossip presence may have observed the remote rejoin AFTER this
                // entry was established — meaning the existing QUIC stream points
                // at a dead remote that iroh's idle timeout hasn't yet noticed.
                // Writes to that stream would silently succeed locally and drop
                // bytes on the floor. Evict and redial.
                if self.dm_entry_predates_recent_rejoin(peer_id).await {
                    tracing::info!(
                        "DM entry for {peer_id} pre-dates recent gossip rejoin; evicting + redialing"
                    );
                    self.cleanup_dm(peer_id, Some(b"dm_entry_predates_rejoin"), None)
                        .await;
                    continue;
                }
                return Ok(());
            }

            if self.dm_connect_in_progress(peer_id) {
                self.wait_for_dm_connecting_to_finish(peer_id).await?;
                continue;
            }

            match self.connect_dm(peer_id).await {
                Ok(()) => return Ok(()),
                Err(_) if self.dm_peer_connected(peer_id).await => return Ok(()),
                Err(err) if self.dm_connect_in_progress(peer_id) => {
                    tracing::debug!("DM connect for {peer_id} raced with another attempt: {err}");
                    self.wait_for_dm_connecting_to_finish(peer_id).await?;
                }
                Err(err) => {
                    return Err(anyhow::anyhow!(
                        "failed to connect DM peer {peer_id}: {err}"
                    ));
                }
            }
        }
    }

    pub(super) async fn write_dm_frame(&self, peer_id: &str, data: &[u8]) -> Result<()> {
        let stream = {
            let dm_peers = self.dm_peers.lock().await;
            dm_peers.get(peer_id).map(|p| {
                (
                    p.dm_send.clone(),
                    p.dm_send_attached.clone(),
                    p.connection.stable_id(),
                )
            })
        };
        let Some((s, attached, connection_id)) = stream else {
            anyhow::bail!("DM peer {peer_id} is not connected");
        };

        let result =
            write_frame_or_reset_tracked(&s, Some(&attached), data, DM_WRITE_TIMEOUT, "DM").await;
        if let Err(error) = &result {
            if error.is_stalled() {
                // The reset stream can't be reopened on this path. Retire it
                // now: closing a dedicated connection also makes the peer drop
                // its (otherwise still "live") entry, so our redial isn't
                // rejected by arbitration against it. A DM riding a call
                // connection only loses its entry; the peer notices the reset
                // on its reader (`handle_bi_stream`).
                self.cleanup_dm(peer_id, Some(b"dm_stream_stalled"), Some(connection_id))
                    .await;
            }
        }
        result.map_err(|e| anyhow::anyhow!("DM write to peer {peer_id} failed: {e}"))
    }

    /// Writes one DM frame to the current stream without connecting, reconnecting,
    /// or retrying. Intended for multi-frame protocols whose receiver state is
    /// stream-local after the caller has performed an initial connection ensure.
    pub async fn send_dm_frame_strict(&self, peer_id: &str, message: &DmMessage) -> Result<()> {
        let data = serde_json::to_vec(message)?;
        self.write_dm_frame(peer_id, &data).await.map_err(|err| {
            anyhow::anyhow!("failed to send DM to peer {peer_id} without retry: {err}")
        })
    }

    pub async fn send_dm(&self, peer_id: &str, message: &DmMessage) -> Result<()> {
        // Recorded before writing: the callee's decline may come back faster
        // than our write returns. Every send path (incl. the retry) is covered.
        let is_invite = matches!(message, DmMessage::CallInvite { .. });
        if is_invite {
            self.record_pending_invitee(peer_id);
        }
        let result = self.send_dm_with_retry(peer_id, message).await;
        if result.is_err() && is_invite {
            self.lock_pending_invitees().remove(peer_id);
        }
        result
    }

    async fn send_dm_with_retry(&self, peer_id: &str, message: &DmMessage) -> Result<()> {
        self.ensure_dm_connected(peer_id).await?;

        // Capture the connection id we're about to write on, so a write-failure
        // cleanup can't accidentally evict a fresher entry that landed mid-flight.
        let active_connection_id = {
            let dm_peers = self.dm_peers.lock().await;
            dm_peers.get(peer_id).map(|p| p.connection.stable_id())
        };

        let data = serde_json::to_vec(message)?;
        match self.write_dm_frame(peer_id, &data).await {
            Ok(()) => Ok(()),
            Err(first_err) => {
                tracing::warn!("DM write to peer {peer_id} failed; reconnecting once: {first_err}");
                self.cleanup_dm(peer_id, Some(b"dm_write_failed"), active_connection_id)
                    .await;

                self.ensure_dm_connected(peer_id).await.map_err(|reconnect_err| {
                    anyhow::anyhow!(
                        "failed to reconnect DM peer {peer_id} after write failure: {reconnect_err}; original write error: {first_err}"
                    )
                })?;

                self.write_dm_frame(peer_id, &data).await.map_err(|retry_err| {
                    anyhow::anyhow!(
                        "failed to send DM to peer {peer_id} after reconnect retry: {retry_err}; original write error: {first_err}"
                    )
                })
            }
        }
    }

    // ── Durable outbox ──────────────────────────────────────────────────

    pub(crate) fn emit_dm_status(&self, peer_id: &str, id: &str, status: &str, reason: Option<String>) {
        self.event_tx.send(Event::DmStatusChanged {
            peer_id: peer_id.to_string(),
            id: id.to_string(),
            status: status.to_string(),
            reason,
        });
    }

    /// Persists an outgoing text DM (status `sending`) before any network
    /// work, so it survives the peer being offline or the app quitting.
    pub fn persist_outgoing_text(
        &self,
        peer_id: &str,
        content: &str,
        id: Option<String>,
        reply_to_id: Option<String>,
        reply_preview: Option<String>,
    ) -> Result<crate::storage::StoredDmMessage> {
        if content.len() > MAX_DM_TEXT_BYTES {
            anyhow::bail!("DM text too long");
        }
        let id = id
            .filter(|id| crate::blobs::is_valid_transfer_id(id))
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let reply_to_id = reply_to_id.filter(|r| crate::blobs::is_valid_transfer_id(r));
        let reply_preview = reply_preview.map(|p| p.chars().take(200).collect::<String>());
        let row = crate::storage::StoredDmMessage {
            id,
            peer_id: peer_id.to_string(),
            direction: "out".into(),
            kind: "text".into(),
            content: content.to_string(),
            file_name: None,
            file_size: None,
            file_hash: None,
            local_path: None,
            status: "sending".into(),
            fail_reason: None,
            timestamp: crate::storage::Storage::now_ms(),
            is_read: true,
            is_request: false,
            reply_to_id,
            reply_preview,
            voice_duration_ms: None,
        };
        if !self.storage.insert_dm_message(&row)? {
            // Same client id re-sent: hand back the stored row.
            return self
                .storage
                .get_dm_message_for_peer(peer_id, &row.id)?
                .ok_or_else(|| anyhow::anyhow!("message id collision"));
        }
        Ok(row)
    }

    async fn deliver_dm_row(
        &self,
        row: &crate::storage::StoredDmMessage,
        message: &DmMessage,
        retryable: &[&str],
        success_from: &[&str],
        success_status: &str,
    ) -> Result<()> {
        if self.peer_trust(&row.peer_id) == PeerTrust::Blocked {
            let reason = "peer is blocked".to_string();
            if self.storage.transition_dm_status_for_peer(
                &row.peer_id,
                &row.id,
                retryable,
                "failed",
                Some(&reason),
            )? {
                self.emit_dm_status(&row.peer_id, &row.id, "failed", Some(reason.clone()));
            }
            anyhow::bail!(reason);
        }
        match self.send_dm(&row.peer_id, message).await {
            Ok(()) => {
                // Conditional: a fast Ack may already have advanced the status.
                if self.storage.transition_dm_status_for_peer(
                    &row.peer_id,
                    &row.id,
                    success_from,
                    success_status,
                    None,
                )? {
                    self.emit_dm_status(&row.peer_id, &row.id, success_status, None);
                }
                Ok(())
            }
            Err(e) => {
                let reason = e.to_string();
                if self.storage.transition_dm_status_for_peer(
                    &row.peer_id,
                    &row.id,
                    retryable,
                    "queued",
                    Some(&reason),
                )? {
                    self.emit_dm_status(&row.peer_id, &row.id, "queued", Some(reason));
                }
                Err(e)
            }
        }
    }

    /// Dispatches delivery of a persisted outgoing DM row based on its kind.
    pub async fn deliver_stored_row(&self, row: &crate::storage::StoredDmMessage) -> Result<()> {
        match row.kind.as_str() {
            "file" => self.deliver_stored_file_offer(row).await,
            "voice" => self.deliver_stored_voice_note(row).await,
            _ => self.deliver_stored_text(row).await,
        }
    }

    /// Tries to deliver a persisted outgoing text. On success it becomes
    /// `sent` (then `delivered` on the peer's Ack); if the peer is
    /// unreachable it is marked `queued` — not lost — and retried by
    /// `flush_outbox` when the peer comes back.
    pub async fn deliver_stored_text(&self, row: &crate::storage::StoredDmMessage) -> Result<()> {
        const RETRYABLE: &[&str] = &["sending", "queued", "failed"];
        let message = DmMessage::Text {
            content: row.content.clone(),
            timestamp: row.timestamp,
            id: Some(row.id.clone()),
            reply_to_id: row.reply_to_id.clone(),
            reply_preview: row.reply_preview.clone(),
        };
        self.deliver_dm_row(row, &message, RETRYABLE, RETRYABLE, "sent")
            .await
    }

    /// Tries to deliver a persisted outgoing file offer. If the peer is
    /// unreachable, marks it `queued` so `flush_outbox` retries it on reconnect.
    pub async fn deliver_stored_file_offer(&self, row: &crate::storage::StoredDmMessage) -> Result<()> {
        const RETRYABLE: &[&str] = &["sending", "queued", "failed", "offered"];
        let Some(name) = row.file_name.clone() else {
            anyhow::bail!("file offer missing name");
        };
        let Some(hash) = row.file_hash.clone() else {
            anyhow::bail!("file offer missing hash");
        };
        let size = row.file_size.unwrap_or(0);
        let offer = DmMessage::FileOffer {
            id: row.id.clone(),
            name,
            size,
            hash,
        };
        self.deliver_dm_row(row, &offer, RETRYABLE, &["sending", "queued", "failed"], "offered")
            .await
    }

    /// Tries to deliver a persisted outgoing voice note.
    pub async fn deliver_stored_voice_note(&self, row: &crate::storage::StoredDmMessage) -> Result<()> {
        const RETRYABLE: &[&str] = &["sending", "queued", "failed"];
        let Some(hash) = row.file_hash.clone() else {
            anyhow::bail!("voice note missing hash");
        };
        let mime = row
            .file_name
            .clone()
            .unwrap_or_else(|| "audio/webm".to_string());
        let size = row.file_size.unwrap_or(0);
        let duration_ms = row.voice_duration_ms.unwrap_or(0);
        // Attach inline base64 for voice notes <= 350 KiB (~467 KiB base64, safely under
        // even legacy 512 KiB DM frame limits) so browser/PWA peers without iroh-blobs
        // can play native voice notes directly.
        const MAX_INLINE_NATIVE_VOICE_BYTES: u64 = 350 * 1024;
        let data_base64 = if size > 0 && size <= MAX_INLINE_NATIVE_VOICE_BYTES {
            match row.local_path.as_deref() {
                Some(path) => tokio::fs::read(path).await.ok().map(|bytes| {
                    use base64::Engine as _;
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                }),
                None => None,
            }
        } else {
            None
        };
        let msg = DmMessage::VoiceNote {
            id: row.id.clone(),
            hash,
            mime,
            size,
            duration_ms,
            timestamp: row.timestamp as i64,
            data_base64,
        };
        self.deliver_dm_row(row, &msg, RETRYABLE, RETRYABLE, "sent")
            .await
    }

    /// Re-sends `peer_id`'s queued/failed texts, file offers and voice notes in
    /// order; stops at the first failure (the peer went away again). At most
    /// one flush per peer runs.
    pub async fn flush_outbox(&self, peer_id: &str) {
        {
            let mut flushing = self
                .outbox_flushing
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if !flushing.insert(peer_id.to_string()) {
                return;
            }
        }
        let pending = self.storage.list_pending_outbox(Some(peer_id)).unwrap_or_default();
        for row in pending {
            if self.deliver_stored_row(&row).await.is_err() {
                break;
            }
        }
        self.outbox_flushing
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(peer_id);
    }

    pub fn spawn_outbox_flush(&self, peer_id: String) {
        let has_pending = self
            .storage
            .list_pending_outbox(Some(&peer_id))
            .map(|rows| !rows.is_empty())
            .unwrap_or(false);
        if !has_pending {
            return;
        }
        let manager = self.clone();
        tokio::spawn(async move { manager.flush_outbox(&peer_id).await });
    }

    /// A peer acked our text or voice note `id`: mark it delivered.
    pub(super) fn mark_outgoing_delivered(&self, peer_id: &str, id: &str) {
        let Ok(Some(row)) = self.storage.get_dm_message_for_peer(peer_id, id) else {
            return;
        };
        if row.direction != "out" || !matches!(row.kind.as_str(), "text" | "voice") {
            return;
        }
        if self
            .storage
            .transition_dm_status_for_peer(
                peer_id,
                id,
                &["sending", "sent", "queued", "failed"],
                "delivered",
                None,
            )
            .unwrap_or(false)
        {
            self.emit_dm_status(peer_id, id, "delivered", None);
        }
    }

    // ── File offers (iroh-blobs) ────────────────────────────────────────

    /// A contact offered a file: validate and persist it as `offered`.
    pub(super) async fn handle_file_offer(&self, peer_id: &str, id: &str, name: &str, size: u64, hash: &str) {
        if !crate::blobs::is_valid_transfer_id(id) {
            tracing::warn!("Ignoring file offer with invalid id from {peer_id}");
            return;
        }
        let rejection = if size > crate::blobs::MAX_FILE_SIZE {
            Some("file too large")
        } else if crate::blobs::parse_hash(hash).is_err() {
            Some("invalid file hash")
        } else {
            None
        };
        if let Some(reason) = rejection {
            let reject = DmMessage::FileReject {
                id: id.to_string(),
                reason: reason.to_string(),
            };
            if let Err(e) = self.send_dm_frame_strict(peer_id, &reject).await {
                tracing::debug!("Failed to send FileReject for {id} to {peer_id}: {e}");
            }
            return;
        }
        let row = crate::storage::StoredDmMessage {
            id: id.to_string(),
            peer_id: peer_id.to_string(),
            direction: "in".into(),
            kind: "file".into(),
            content: String::new(),
            file_name: Some(crate::blobs::sanitize_file_name(name)),
            file_size: Some(size),
            file_hash: Some(hash.to_string()),
            local_path: None,
            status: "offered".into(),
            fail_reason: None,
            timestamp: crate::storage::Storage::now_ms(),
            is_read: false,
            is_request: false,
            reply_to_id: None,
            reply_preview: None,
            voice_duration_ms: None,
        };
        match self.storage.insert_dm_message(&row) {
            Ok(true) => self.event_tx.send(Event::DmFileOffered {
                peer_id: peer_id.to_string(),
                file_id: id.to_string(),
                message: row,
            }),
            Ok(false) => tracing::debug!("Duplicate file offer {id} from {peer_id}"),
            Err(e) => tracing::warn!("Failed to persist file offer from {peer_id}: {e}"),
        }
    }

    fn outgoing_file(&self, peer_id: &str, id: &str) -> Option<crate::storage::StoredDmMessage> {
        let row = self.storage.get_dm_message_for_peer(peer_id, id).ok().flatten()?;
        (row.direction == "out" && row.kind == "file").then_some(row)
    }

    /// The receiver saved our file.
    pub(super) fn handle_file_ack(&self, peer_id: &str, id: &str) {
        if self.outgoing_file(peer_id, id).is_none() {
            return;
        }
        if self
            .storage
            .transition_dm_status_for_peer(
                peer_id,
                id,
                &["offered", "sending", "receiving", "queued"],
                "completed",
                None,
            )
            .unwrap_or(false)
        {
            self.event_tx.send(Event::DmFileCompleted {
                peer_id: peer_id.to_string(),
                file_id: id.to_string(),
            });
        }
    }

    /// The receiver declined our file (or failed to fetch it).
    pub(super) fn handle_file_reject(&self, peer_id: &str, id: &str, reason: &str) {
        if self.outgoing_file(peer_id, id).is_none() {
            return;
        }
        let reason: String = reason.chars().take(MAX_FILE_REJECT_REASON_CHARS).collect();
        if self
            .storage
            .transition_dm_status_for_peer(
                peer_id,
                id,
                &["offered", "sending", "receiving", "queued"],
                "rejected",
                Some(&reason),
            )
            .unwrap_or(false)
        {
            self.event_tx.send(Event::DmFileTransferFailed {
                peer_id: peer_id.to_string(),
                file_id: id.to_string(),
                reason: Some(reason),
            });
        }
    }

    // ── Voice Notes ────────────────────────────────────────────────────

    pub(crate) fn fail_incoming_transfer(&self, peer_id: &str, file_id: &str, reason: String) {
        if matches!(
            self.storage.transition_dm_status_for_peer(
                peer_id,
                file_id,
                &["receiving"],
                "failed",
                Some(&reason),
            ),
            Ok(true)
        ) {
            self.event_tx.send(Event::DmFileTransferFailed {
                peer_id: peer_id.to_string(),
                file_id: file_id.to_string(),
                reason: Some(reason),
            });
        }
    }

    async fn complete_incoming_voice_note(
        &self,
        peer_id: &str,
        file_id: &str,
        path: std::path::PathBuf,
    ) {
        let local_path = path.to_string_lossy().to_string();
        if matches!(
            self.storage
                .update_dm_file_saved_for_peer(peer_id, file_id, &local_path),
            Ok(true)
        ) {
            self.event_tx.send(Event::DmFileSaved {
                peer_id: peer_id.to_string(),
                file_id: file_id.to_string(),
                local_path,
            });
            let _ = self
                .send_dm(peer_id, &DmMessage::Ack { id: file_id.to_string() })
                .await;
        } else {
            let _ = tokio::fs::remove_file(&path).await;
        }
    }

    pub(super) fn handle_voice_note(
        &self,
        peer_id: &str,
        id: &str,
        hash: &str,
        mime: &str,
        size: u64,
        duration_ms: u64,
        data_base64: Option<&str>,
        mut dm_msg: DmMessage,
    ) {
        if !crate::blobs::is_valid_transfer_id(id) {
            tracing::warn!("Ignoring voice note with invalid id from {peer_id}");
            return;
        }
        let clean_mime: String = mime.chars().take(64).collect();
        if !clean_mime.starts_with("audio/") {
            tracing::warn!("Ignoring voice note with non-audio mime from {peer_id}");
            return;
        }

        // Inline base64 path (browser/PWA peers or small native voice notes).
        let inline_bytes = match data_base64.filter(|b| !b.is_empty()) {
            Some(b64) => {
                use base64::Engine as _;
                match base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()) {
                    Ok(bytes)
                        if !bytes.is_empty()
                            && (bytes.len() as u64) <= crate::blobs::MAX_VOICE_NOTE_SIZE =>
                    {
                        Some(bytes)
                    }
                    Ok(_) => {
                        tracing::warn!("Ignoring inline voice note with invalid size from {peer_id}");
                        return;
                    }
                    Err(_) => {
                        tracing::warn!("Ignoring voice note with invalid base64 from {peer_id}");
                        return;
                    }
                }
            }
            None => None,
        };

        let validated_hash = if !hash.is_empty() {
            crate::blobs::parse_hash(hash).ok()
        } else {
            None
        };

        let parsed_hash = if inline_bytes.is_some() {
            None
        } else {
            if size == 0 || size > crate::blobs::MAX_VOICE_NOTE_SIZE {
                tracing::warn!("Ignoring voice note with invalid size ({size}) from {peer_id}");
                return;
            }
            match validated_hash {
                Some(h) => Some(h),
                None => {
                    tracing::warn!("Ignoring voice note with invalid hash from {peer_id}");
                    return;
                }
            }
        };

        // Ensure storage/download prerequisites are ready BEFORE persisting a
        // `"receiving"` row so we never strand an orphan receiving entry.
        let Some((blobs, voice_dir)) = self.blobs.get().cloned() else {
            return;
        };
        let blob_fetch_params = if inline_bytes.is_none() {
            let Some(parsed_hash) = parsed_hash else {
                return;
            };
            let Some(endpoint) = self.endpoint.get().cloned() else {
                return;
            };
            let Ok(peer_key) = peer_id.parse::<iroh::PublicKey>() else {
                return;
            };
            Some((parsed_hash, endpoint, peer_key))
        } else {
            None
        };

        let effective_size = inline_bytes
            .as_ref()
            .map(|b| b.len() as u64)
            .unwrap_or(size);
        let row = crate::storage::StoredDmMessage {
            id: id.to_string(),
            peer_id: peer_id.to_string(),
            direction: "in".into(),
            kind: "voice".into(),
            content: String::new(),
            file_name: Some(clean_mime.clone()),
            file_size: Some(effective_size),
            file_hash: validated_hash.map(|h| h.to_hex()),
            local_path: None,
            status: "receiving".into(),
            fail_reason: None,
            timestamp: crate::storage::Storage::now_ms(),
            is_read: false,
            is_request: false,
            reply_to_id: None,
            reply_preview: None,
            voice_duration_ms: Some(duration_ms),
        };
        let inserted = match self.storage.insert_dm_message(&row) {
            Ok(inserted) => inserted,
            Err(e) => {
                tracing::warn!("Failed to persist voice note from {peer_id}: {e}");
                return;
            }
        };
        if !inserted {
            let manager = self.clone();
            let peer_id = peer_id.to_string();
            let id = id.to_string();
            tokio::spawn(async move {
                let _ = manager
                    .send_dm_frame_strict(&peer_id, &DmMessage::Ack { id })
                    .await;
            });
            return;
        }
        if let DmMessage::VoiceNote { data_base64, .. } = &mut dm_msg {
            *data_base64 = None;
        }
        self.event_tx.send(Event::DmReceived {
            peer_id: peer_id.to_string(),
            message: dm_msg,
            is_request: false,
            stored: Some(row),
        });

        if let Some(bytes) = inline_bytes {
            let manager = self.clone();
            let peer_id = peer_id.to_string();
            let file_id = id.to_string();
            tokio::spawn(async move {
                let ext = voice_extension_for_mime(&clean_mime);
                if let Err(e) = tokio::fs::create_dir_all(&voice_dir).await {
                    manager.fail_incoming_transfer(
                        &peer_id,
                        &file_id,
                        format!("could not create voice note dir: {e}"),
                    );
                    return;
                }
                let unique = uuid::Uuid::new_v4();
                let temp = voice_dir.join(format!(".nafaq-part-{unique}"));
                let dest = voice_dir.join(format!("{unique}-{file_id}.{ext}"));
                let written = async {
                    tokio::fs::write(&temp, &bytes).await?;
                    tokio::fs::rename(&temp, &dest).await?;
                    std::io::Result::Ok(())
                }
                .await;
                match written {
                    Ok(()) => {
                        manager
                            .complete_incoming_voice_note(&peer_id, &file_id, dest)
                            .await;
                    }
                    Err(e) => {
                        let _ = tokio::fs::remove_file(&temp).await;
                        manager.fail_incoming_transfer(
                            &peer_id,
                            &file_id,
                            format!("could not save voice note: {e}"),
                        );
                    }
                }
            });
            return;
        }

        let Some((parsed_hash, endpoint, peer_key)) = blob_fetch_params else {
            return;
        };
        let manager = self.clone();
        let peer_id = peer_id.to_string();
        let file_id = id.to_string();
        tokio::spawn(async move {
            let relay = crate::relay_config::resolve_peer_relay(&manager.storage, &peer_id);
            let fetched = blobs
                .fetch_from_peer(&endpoint, peer_key, relay, parsed_hash, size, |_| {})
                .await;
            if let Err(e) = fetched {
                manager.fail_incoming_transfer(&peer_id, &file_id, e.to_string());
                return;
            }
            let ext = voice_extension_for_mime(&clean_mime);
            let file_name = format!("{}-{file_id}.{ext}", uuid::Uuid::new_v4());
            match blobs.export_unique(parsed_hash, &voice_dir, &file_name).await {
                Ok(path) => {
                    blobs.remove_blob(parsed_hash).await;
                    manager
                        .complete_incoming_voice_note(&peer_id, &file_id, path)
                        .await;
                }
                Err(e) => {
                    manager.fail_incoming_transfer(
                        &peer_id,
                        &file_id,
                        format!("could not save voice note: {e}"),
                    );
                }
            }
        });
    }

    // ── Group DMs ──────────────────────────────────────────────────────

    pub(super) async fn handle_group_invite(
        &self,
        peer_id: &str,
        room_id: &str,
        room_name: &str,
        members: &[String],
        _timestamp: i64,
    ) {
        const MAX_GROUP_MEMBERS: usize = 64;
        if !crate::blobs::is_valid_transfer_id(room_id) {
            return;
        }
        let clean_name: String = room_name.trim().chars().take(64).collect();
        if clean_name.is_empty() {
            return;
        }
        let existing = match self.storage.get_group_room(room_id) {
            Ok(room) => room,
            Err(e) => {
                tracing::warn!("Failed to look up group room {room_id}: {e}");
                return;
            }
        };
        if let Some(ref room) = existing {
            if !room.members.iter().any(|m| m.peer_id == peer_id) {
                tracing::warn!(
                    "Ignoring GroupInvite update from non-member {peer_id} for existing room {room_id}"
                );
                return;
            }
        }
        let now = crate::storage::Storage::now_ms();
        if let Err(e) = self
            .storage
            .upsert_group_room(room_id, &clean_name, peer_id, now, now)
        {
            tracing::warn!("Failed to save group room {room_id}: {e}");
            return;
        }
        let mut all_members: Vec<String> = Vec::with_capacity(members.len().min(MAX_GROUP_MEMBERS));
        all_members.push(peer_id.to_string());
        if let Some(local_id) = self.local_node_id().await {
            if local_id != peer_id {
                all_members.push(local_id);
            }
        }
        for raw in members {
            if all_members.len() >= MAX_GROUP_MEMBERS {
                break;
            }
            if let Some(canon) = canonical_node_id(raw) {
                if !all_members.contains(&canon) {
                    all_members.push(canon);
                }
            }
        }
        let mut current_count = existing.as_ref().map(|r| r.members.len()).unwrap_or(0);
        let existing_set: HashSet<String> = existing
            .as_ref()
            .map(|r| r.members.iter().map(|m| m.peer_id.clone()).collect())
            .unwrap_or_default();
        for member in all_members {
            if !existing_set.contains(&member) {
                if current_count >= MAX_GROUP_MEMBERS {
                    break;
                }
                current_count += 1;
            }
            let display_name = self
                .storage
                .get_contact(&member)
                .ok()
                .flatten()
                .map(|c| c.display_name);
            let _ = self
                .storage
                .add_group_member(room_id, &member, display_name.as_deref(), now);
        }
        if let Ok(Some(room)) = self.storage.get_group_room(room_id) {
            self.event_tx.send(Event::GroupRoomUpdated { room });
        }
    }

    pub(super) async fn handle_group_text(
        &self,
        peer_id: &str,
        id: &str,
        room_id: &str,
        content: &str,
        reply_to_id: Option<String>,
        _timestamp: i64,
    ) {
        if !crate::blobs::is_valid_transfer_id(id)
            || !crate::blobs::is_valid_transfer_id(room_id)
            || content.is_empty()
            || content.len() > MAX_DM_TEXT_BYTES
        {
            return;
        }
        // Only accept messages for rooms we belong to and from current members.
        let Ok(Some(room)) = self.storage.get_group_room(room_id) else {
            return;
        };
        if !room.members.iter().any(|m| m.peer_id == peer_id) {
            tracing::warn!("Ignoring GroupText from non-member {peer_id} for room {room_id}");
            return;
        }
        let sender_name = self
            .storage
            .get_contact(peer_id)
            .ok()
            .flatten()
            .map(|c| c.display_name);
        let msg = crate::storage::GroupMessage {
            id: id.to_string(),
            room_id: room_id.to_string(),
            sender_id: peer_id.to_string(),
            sender_name,
            content: content.to_string(),
            reply_to_id: reply_to_id.filter(|r| crate::blobs::is_valid_transfer_id(r)),
            timestamp: crate::storage::Storage::now_ms(),
        };
        match self.storage.insert_group_message(&msg) {
            Ok(true) => {
                self.event_tx.send(Event::GroupMessageReceived {
                    room_id: room_id.to_string(),
                    message: msg,
                });
                if let Ok(Some(room)) = self.storage.get_group_room(room_id) {
                    self.event_tx.send(Event::GroupRoomUpdated { room });
                }
            }
            Ok(false) => {}
            Err(e) => tracing::warn!("Failed to persist group message {id}: {e}"),
        }
    }

    pub(super) async fn handle_group_leave(&self, peer_id: &str, room_id: &str) {
        if !crate::blobs::is_valid_transfer_id(room_id) {
            return;
        }
        if self.storage.remove_group_member(room_id, peer_id).unwrap_or(false) {
            if let Ok(Some(room)) = self.storage.get_group_room(room_id) {
                self.event_tx.send(Event::GroupRoomUpdated { room });
            }
        }
    }

    /// Tells a trusted contact which relay to reach us on.
    pub async fn send_relay_update(&self, peer_id: &str, relay_url: String) {
        if self.peer_trust(peer_id) != PeerTrust::Trusted {
            return;
        }
        let message = DmMessage::RelayUpdate { relay_url };
        if let Err(e) = self.send_dm_frame_strict(peer_id, &message).await {
            tracing::debug!("relay update to {peer_id} failed: {e}");
        }
    }

    /// Announces `relay_url` to every DM-connected or presence-online
    /// trusted contact, concurrently.
    pub async fn broadcast_relay_update(&self, relay_url: &str) {
        let mut peers: HashSet<String> = self.dm_peers.lock().await.keys().cloned().collect();
        if let Some(presence) = self.presence.get() {
            peers.extend(
                presence
                    .snapshot()
                    .await
                    .into_iter()
                    .filter_map(|(id, online)| online.then_some(id)),
            );
        }
        let message = DmMessage::RelayUpdate {
            relay_url: relay_url.to_string(),
        };
        let sends = peers
            .into_iter()
            .filter(|peer_id| self.peer_trust(peer_id) == PeerTrust::Trusted)
            .map(|peer_id| {
                let message = &message;
                async move {
                    match tokio::time::timeout(RELAY_UPDATE_TIMEOUT, self.send_dm(&peer_id, message)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => tracing::info!("relay update to {peer_id} failed: {e}"),
                        Err(_) => tracing::info!("relay update to {peer_id} timed out"),
                    }
                }
            });
        futures_util::future::join_all(sends).await;
    }

    /// A trusted contact moved relays: validate, persist, re-point presence
    /// dials and tell the UI.
    pub(super) async fn handle_relay_update(&self, peer_id: &str, relay_url: &str) {
        let url = match crate::relay_config::validate_public_relay_url(relay_url).await {
            Ok(url) => url,
            Err(e) => {
                tracing::info!("Ignoring relay update from {peer_id}: {e}");
                return;
            }
        };
        let stored = (!crate::relay_config::is_default_relay(&url))
            .then(|| crate::relay_config::display_url(&url));
        if self.storage.contact_relay_url(peer_id).ok().flatten() == stored {
            return;
        }
        let updated_at = crate::storage::Storage::now_ms();
        match self.storage.update_contact_relay(peer_id, stored.as_deref(), updated_at) {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                tracing::warn!("Failed to save relay for {peer_id}: {e}");
                return;
            }
        }
        if let (Some(presence), Ok(key)) = (self.presence.get(), peer_id.parse::<iroh::PublicKey>()) {
            presence.set_peer_relay(key, url);
        }
        self.event_tx.send(Event::ContactRelayUpdated {
            peer_id: peer_id.to_string(),
            relay_url: stored,
            updated_at,
        });
    }

    #[cfg(test)]
    pub async fn disconnect_dm(&self, peer_id: &str) {
        self.cleanup_dm(peer_id, Some(b"dm_closed"), None).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_dm_ids_evict_the_least_recently_active_peer() {
        let mut recent = RecentDmIds::default();
        for n in 0..RECENT_DM_PEERS_CAPACITY {
            assert!(!recent.check_and_insert(&format!("peer-{n}"), "m"));
        }
        // peer-0 becomes the most recently active; peer-1 is now the LRU.
        assert!(recent.check_and_insert("peer-0", "m"));
        assert!(!recent.check_and_insert("newcomer", "m"));
        assert_eq!(recent.peers.len(), RECENT_DM_PEERS_CAPACITY);
        assert!(!recent.peers.contains_key("peer-1"));
        assert!(
            recent.check_and_insert("peer-0", "m"),
            "peer-0 kept its ids"
        );
    }

    #[test]
    fn dm_arbitration_covers_redial_crossed_dial_and_unknown_local_id() {
        use ConnectionDirection::{Inbound, Outbound};
        // Same direction: always a redial, regardless of ids.
        assert_eq!(
            arbitrate_dm_candidate(Some("node-a"), "node-z", Inbound, Inbound),
            DmArbitration::Redial
        );
        assert_eq!(
            arbitrate_dm_candidate(None, "node-z", Outbound, Outbound),
            DmArbitration::Redial
        );
        // Crossed dial: the higher id keeps its outbound connection.
        assert_eq!(
            arbitrate_dm_candidate(Some("node-z"), "node-a", Inbound, Outbound),
            DmArbitration::CandidateWins
        );
        assert_eq!(
            arbitrate_dm_candidate(Some("node-z"), "node-a", Outbound, Inbound),
            DmArbitration::ExistingWins
        );
        assert_eq!(
            arbitrate_dm_candidate(None, "node-a", Outbound, Inbound),
            DmArbitration::Undecidable
        );
    }

    #[test]
    fn voice_extension_and_mime_roundtrip() {
        for (mime, ext) in [
            ("audio/ogg", "ogg"),
            ("audio/mp4", "m4a"),
            ("audio/mpeg", "mp3"),
            ("audio/wav", "wav"),
            ("audio/webm", "webm"),
        ] {
            assert_eq!(voice_extension_for_mime(mime), ext);
            assert_eq!(
                voice_mime_for_extension(std::path::Path::new(&format!("clip.{ext}"))),
                mime
            );
        }
    }

    fn make_dm_test_manager() -> (ConnectionManager, broadcast::Receiver<Event>) {
        let (ui_tx, ui_rx) = broadcast::channel::<Event>(64);
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(8);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(8);
        let (bus, _internal_rx) = crate::events::EventBus::with_ui(ui_tx);
        let storage = Storage::open_in_memory().unwrap();
        let mgr = ConnectionManager::new(
            bus,
            audio_tx,
            video_tx,
            Arc::new(Mutex::new(None)),
            storage,
        );
        (mgr, ui_rx)
    }

    fn trust_peer(mgr: &ConnectionManager, peer_id: &str) {
        mgr.storage
            .upsert_contact(&crate::messages::Contact {
                node_id: peer_id.to_string(),
                display_name: "Trusted".into(),
                added_at: 1,
                last_seen: 1,
                source: crate::messages::ContactSource::Manual,
                blocked: false,
                relay_url: None,
                relay_updated_at: None,
            })
            .unwrap();
    }

    #[tokio::test]
    async fn group_dm_enforces_membership_cap_and_local_timestamps() {
        let (mgr, _rx) = make_dm_test_manager();
        let member_a = iroh::SecretKey::generate().public().to_string();
        let outsider = iroh::SecretKey::generate().public().to_string();
        trust_peer(&mgr, &member_a);
        trust_peer(&mgr, &outsider);

        // Send 100 members and a malicious i64::MAX timestamp.
        let many: Vec<String> = (0..100)
            .map(|_| iroh::SecretKey::generate().public().to_string())
            .collect();
        mgr.handle_group_invite(&member_a, "room-1", "Crew", &many, i64::MAX)
            .await;

        let room = mgr.storage.get_group_room("room-1").unwrap().unwrap();
        assert!(room.members.len() <= 64, "member count must be capped at 64");
        assert!(room.updated_at < i64::MAX as u64, "must use local timestamp");

        // Outsider cannot hijack an existing room via GroupInvite or inject GroupText.
        mgr.handle_group_invite(&outsider, "room-1", "Hijacked", &[outsider.clone()], 1)
            .await;
        let room_after = mgr.storage.get_group_room("room-1").unwrap().unwrap();
        assert_eq!(room_after.name, "Crew");
        assert!(!room_after.members.iter().any(|m| m.peer_id == outsider));

        mgr.handle_group_text(&outsider, "gm-1", "room-1", "spoof", None, i64::MAX)
            .await;
        assert!(mgr.storage.list_group_messages("room-1", 10, None).unwrap().is_empty());

        // Real member can post, and local timestamp is used.
        mgr.handle_group_text(&member_a, "gm-1", "room-1", "hello", None, i64::MAX)
            .await;
        let msgs = mgr.storage.list_group_messages("room-1", 10, None).unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].timestamp < i64::MAX as u64);
    }

    #[tokio::test]
    async fn unsolicited_call_decline_and_untrusted_call_signals_do_not_pollute_history() {
        let (mgr, mut rx) = make_dm_test_manager();
        let trusted = iroh::SecretKey::generate().public().to_string();
        let unknown = iroh::SecretKey::generate().public().to_string();
        trust_peer(&mgr, &trusted);

        // Untrusted CallDecline and CallCancel are dropped completely.
        let decline_bytes = serde_json::to_vec(&DmMessage::CallDecline).unwrap();
        let cancel_bytes = serde_json::to_vec(&DmMessage::CallCancel).unwrap();
        handle_dm_frame_payload(&mgr, &decline_bytes, &unknown).await;
        handle_dm_frame_payload(&mgr, &cancel_bytes, &unknown).await;
        assert!(rx.try_recv().is_err());
        assert!(mgr.storage.list_call_history(None, 10).unwrap().is_empty());

        // Unsolicited CallDecline from a trusted peer emits event but does not add history.
        handle_dm_frame_payload(&mgr, &decline_bytes, &trusted).await;
        assert!(matches!(rx.try_recv(), Ok(Event::CallDeclineReceived { .. })));
        assert!(mgr.storage.list_call_history(None, 10).unwrap().is_empty());

        // Solicited CallDecline (pending invitee) records history.
        mgr.record_pending_invitee(&trusted);
        handle_dm_frame_payload(&mgr, &decline_bytes, &trusted).await;
        let hist = mgr.storage.list_call_history(Some(&trusted), 10).unwrap();
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].status, "declined");
    }

    #[tokio::test]
    async fn inline_voice_notes_use_unique_files_and_strip_base64_from_event() {
        let (mgr, mut rx) = make_dm_test_manager();
        let voice_dir = std::env::temp_dir().join(format!("nafaq-voice-test-{}", uuid::Uuid::new_v4()));
        mgr.set_blobs(crate::blobs::BlobsService::open_mem(), voice_dir.clone());

        let peer_a = iroh::SecretKey::generate().public().to_string();
        let peer_b = iroh::SecretKey::generate().public().to_string();
        trust_peer(&mgr, &peer_a);
        trust_peer(&mgr, &peer_b);

        use base64::Engine as _;
        let b64_a = base64::engine::general_purpose::STANDARD.encode(b"voice-from-a");
        let b64_b = base64::engine::general_purpose::STANDARD.encode(b"voice-from-b");

        let msg_a = DmMessage::VoiceNote {
            id: "same-voice-id".into(),
            hash: "not-a-valid-hash".into(),
            mime: "audio/ogg".into(),
            size: 12,
            duration_ms: 1000,
            timestamp: 1,
            data_base64: Some(b64_a),
        };
        let msg_b = DmMessage::VoiceNote {
            id: "same-voice-id".into(),
            hash: String::new(),
            mime: "audio/ogg".into(),
            size: 12,
            duration_ms: 1000,
            timestamp: 2,
            data_base64: Some(b64_b),
        };

        handle_dm_frame_payload(&mgr, &serde_json::to_vec(&msg_a).unwrap(), &peer_a).await;
        handle_dm_frame_payload(&mgr, &serde_json::to_vec(&msg_b).unwrap(), &peer_b).await;

        // Verify DmReceived events have data_base64 stripped and invalid hash dropped.
        let mut received_events = 0;
        let mut saved_paths = HashMap::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while saved_paths.len() < 2 && tokio::time::Instant::now() < deadline {
            if let Ok(Ok(evt)) = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
                match evt {
                    Event::DmReceived {
                        message: DmMessage::VoiceNote { data_base64, .. },
                        stored,
                        ..
                    } => {
                        assert!(data_base64.is_none(), "data_base64 must be stripped from DmReceived");
                        assert!(stored.unwrap().file_hash.is_none(), "invalid hash must not be stored");
                        received_events += 1;
                    }
                    Event::DmFileSaved {
                        peer_id,
                        local_path,
                        ..
                    } => {
                        saved_paths.insert(peer_id, local_path);
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(received_events, 2);
        assert_eq!(saved_paths.len(), 2);
        assert_ne!(saved_paths[&peer_a], saved_paths[&peer_b]);
        assert_eq!(std::fs::read(&saved_paths[&peer_a]).unwrap(), b"voice-from-a");
        assert_eq!(std::fs::read(&saved_paths[&peer_b]).unwrap(), b"voice-from-b");
        let _ = std::fs::remove_dir_all(voice_dir);
    }
}
