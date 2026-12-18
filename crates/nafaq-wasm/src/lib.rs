//! Browser/PWA WebAssembly Iroh 1.6 node for Nafaq.
//!
//! Runs an Iroh endpoint in the browser over encrypted WebSockets through Nafaq's
//! relay (`https://iroh-relay.sanad.ink` or any custom V3 relay), speaking Nafaq's
//! DM ALPN (`nafaq/dm/1`) and length-prefixed JSON wire format.

pub mod protocol;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use futures_channel::oneshot;
use futures_util::lock::Mutex as AsyncMutex;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayMap, RelayMode, RelayUrl, SecretKey};
use js_sys::{Function, Promise};
use serde::Serialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{future_to_promise, spawn_local};

use protocol::{
    read_framed, write_framed, ControlAction, DmMessage, MAX_DM_FRAME_BYTES, NAFAQ_DM_ALPN,
    STREAM_DM,
};

/// Bound on individual DM stream writes and incoming stream-type reads on `wasm32`.
const IO_TIMEOUT_MS: u32 = 10_000;

/// Events emitted to the JS `on_event(json_string)` callback.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WasmEvent {
    NodeStarted {
        node_id: String,
        relay_url: String,
    },
    RelayReady {
        node_id: String,
        relay_url: String,
    },
    DmConnected {
        peer_id: String,
    },
    DmDisconnected {
        peer_id: String,
    },
    DmReceived {
        peer_id: String,
        message: DmMessage,
    },
    DmAckReceived {
        peer_id: String,
        id: String,
    },
    CallInviteReceived {
        peer_id: String,
        ticket: String,
    },
    CallDeclineReceived {
        peer_id: String,
    },
    CallCancelReceived {
        peer_id: String,
    },
    CallPeerConnected {
        peer_id: String,
    },
    CallPeerDisconnected {
        peer_id: String,
    },
    ChatReceived {
        peer_id: String,
        message: String,
    },
    ControlReceived {
        peer_id: String,
        action: ControlAction,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize)]
struct SendDmResult {
    status: &'static str,
    acked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

struct DmPeer {
    connection: Connection,
    send: Rc<AsyncMutex<SendStream>>,
}

/// Generation-tagged ACK waiter table so an expired attempt's cancellation
/// never deletes a newer retry's waiter for the same `(peer_id, msg_id)`.
#[derive(Default)]
struct PendingAcks {
    waiters: RefCell<HashMap<(String, String), (u64, oneshot::Sender<()>)>>,
    next_gen: Cell<u64>,
}

impl PendingAcks {
    fn register(&self, peer_id: &str, msg_id: &str) -> (u64, oneshot::Receiver<()>) {
        let gen = self.next_gen.get().wrapping_add(1);
        self.next_gen.set(gen);
        let (tx, rx) = oneshot::channel();
        self.waiters
            .borrow_mut()
            .insert((peer_id.to_string(), msg_id.to_string()), (gen, tx));
        (gen, rx)
    }

    fn resolve(&self, peer_id: &str, msg_id: &str) {
        if let Some((_, tx)) = self
            .waiters
            .borrow_mut()
            .remove(&(peer_id.to_string(), msg_id.to_string()))
        {
            let _ = tx.send(());
        }
    }

    fn cancel(&self, peer_id: &str, msg_id: &str, gen: u64) {
        let mut waiters = self.waiters.borrow_mut();
        let key = (peer_id.to_string(), msg_id.to_string());
        if waiters.get(&key).is_some_and(|(stored_gen, _)| *stored_gen == gen) {
            waiters.remove(&key);
        }
    }

    fn clear(&self) {
        self.waiters.borrow_mut().clear();
    }
}

struct NodeState {
    endpoint: Endpoint,
    node_id: String,
    secret_key_hex: String,
    relay_url: RelayUrl,
    on_event: Function,
    dm_peers: RefCell<HashMap<String, DmPeer>>,
    dial_locks: RefCell<HashMap<String, Rc<AsyncMutex<()>>>>,
    pending_acks: PendingAcks,
}

impl NodeState {
    fn emit(&self, event: &WasmEvent) {
        if let Ok(json) = serde_json::to_string(event) {
            let _ = self.on_event.call1(&JsValue::NULL, &JsValue::from_str(&json));
        }
    }

    fn emit_error(&self, message: impl Into<String>) {
        self.emit(&WasmEvent::Error {
            message: message.into(),
        });
    }

    fn dial_lock_for(&self, peer_id: &str) -> Rc<AsyncMutex<()>> {
        self.dial_locks
            .borrow_mut()
            .entry(peer_id.to_string())
            .or_insert_with(|| Rc::new(AsyncMutex::new(())))
            .clone()
    }

    fn register_dm_peer(
        &self,
        peer_id: String,
        connection: Connection,
        send: SendStream,
    ) -> Rc<AsyncMutex<SendStream>> {
        let new_stable_id = connection.stable_id();
        let send = Rc::new(AsyncMutex::new(send));
        let prev = self.dm_peers.borrow_mut().insert(
            peer_id.clone(),
            DmPeer {
                connection,
                send: send.clone(),
            },
        );
        if let Some(old) = prev {
            if old.connection.stable_id() != new_stable_id {
                old.connection.close(0u32.into(), b"replaced_dm_connection");
            }
        }
        self.emit(&WasmEvent::DmConnected { peer_id });
        send
    }

    fn get_live_dm_send(&self, peer_id: &str) -> Option<(usize, Rc<AsyncMutex<SendStream>>)> {
        let mut peers = self.dm_peers.borrow_mut();
        if let Some(peer) = peers.get(peer_id) {
            if peer.connection.close_reason().is_none() {
                return Some((peer.connection.stable_id(), peer.send.clone()));
            }
            peers.remove(peer_id);
        }
        None
    }

    fn cleanup_dm_peer(&self, peer_id: &str, stable_id: usize) {
        let removed = {
            let mut peers = self.dm_peers.borrow_mut();
            let should_remove = peers
                .get(peer_id)
                .is_some_and(|p| p.connection.stable_id() == stable_id);
            if should_remove {
                peers.remove(peer_id)
            } else {
                None
            }
        };
        if let Some(peer) = removed {
            if peer.connection.close_reason().is_none() {
                peer.connection.close(0u32.into(), b"dm_closed");
            }
            // Drop unused dial lock entries to keep the map bounded.
            let mut locks = self.dial_locks.borrow_mut();
            if locks.get(peer_id).is_some_and(|l| Rc::strong_count(l) == 1) {
                locks.remove(peer_id);
            }
            self.emit(&WasmEvent::DmDisconnected {
                peer_id: peer_id.to_string(),
            });
        }
    }
}

#[cfg(target_arch = "wasm32")]
async fn with_timeout<F, T>(fut: F, timeout_ms: u32) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    use futures_util::future::{select, Either};
    use gloo_timers::future::TimeoutFuture;

    let timeout = TimeoutFuture::new(timeout_ms);
    futures_util::pin_mut!(fut);
    futures_util::pin_mut!(timeout);
    match select(fut, timeout).await {
        Either::Left((val, _)) => Some(val),
        Either::Right((_, _)) => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn with_timeout<F, T>(fut: F, _timeout_ms: u32) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    Some(fut.await)
}

async fn wait_for_ack(rx: oneshot::Receiver<()>, timeout_ms: u32) -> bool {
    matches!(with_timeout(rx, timeout_ms).await, Some(Ok(())))
}

async fn write_framed_with_timeout(
    send: &Rc<AsyncMutex<SendStream>>,
    data: &[u8],
    timeout_ms: u32,
) -> Result<(), String> {
    let mut guard = with_timeout(send.lock(), timeout_ms)
        .await
        .ok_or_else(|| "Timed out waiting for DM send stream".to_string())?;
    match with_timeout(write_framed(&mut guard, data), timeout_ms).await {
        Some(Ok(())) => Ok(()),
        Some(Err(e)) => Err(format!("Failed to write DM frame: {e}")),
        None => {
            let _ = guard.reset(0u32.into());
            Err("Timed out writing DM frame".to_string())
        }
    }
}

fn parse_or_generate_secret_key(secret_key_hex: Option<String>) -> Result<SecretKey, JsValue> {
    match secret_key_hex.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(hex_str) => {
            let bytes = hex::decode(hex_str)
                .map_err(|e| JsValue::from_str(&format!("Invalid secret_key_hex: {e}")))?;
            let key_bytes: [u8; 32] = bytes.try_into().map_err(|v: Vec<u8>| {
                JsValue::from_str(&format!(
                    "Invalid secret_key_hex length: expected 32 bytes (64 hex chars), got {} bytes",
                    v.len()
                ))
            })?;
            Ok(SecretKey::from_bytes(&key_bytes))
        }
        None => Ok(SecretKey::generate()),
    }
}

fn canonical_peer_key(peer_id: &str) -> Result<PublicKey, JsValue> {
    peer_id
        .trim()
        .to_ascii_lowercase()
        .parse::<PublicKey>()
        .map_err(|e| JsValue::from_str(&format!("Invalid peer_id '{peer_id}': {e}")))
}

fn ack_id_for_inbound_dm(dm_msg: &DmMessage) -> Option<String> {
    match dm_msg {
        DmMessage::Text { id: Some(msg_id), .. } => Some(msg_id.clone()),
        DmMessage::VoiceNote {
            id,
            data_base64,
            ..
        } if data_base64.as_deref().is_some_and(|s| !s.is_empty()) => Some(id.clone()),
        _ => None,
    }
}

fn handle_dm_frame(
    state: &Rc<NodeState>,
    peer_id: &str,
    send: &Rc<AsyncMutex<SendStream>>,
    data: &[u8],
) {
    let Ok(dm_msg) = serde_json::from_slice::<DmMessage>(data) else {
        // Matches native Nafaq: drop unrecognized / malformed single frame, keep reading stream.
        return;
    };

    match &dm_msg {
        DmMessage::Heartbeat => return,
        DmMessage::Ack { id } => {
            state.pending_acks.resolve(peer_id, id);
            state.emit(&WasmEvent::DmAckReceived {
                peer_id: peer_id.to_string(),
                id: id.clone(),
            });
            return;
        }
        DmMessage::CallInvite { ticket } => {
            state.emit(&WasmEvent::CallInviteReceived {
                peer_id: peer_id.to_string(),
                ticket: ticket.clone(),
            });
            return;
        }
        DmMessage::CallDecline => {
            state.emit(&WasmEvent::CallDeclineReceived {
                peer_id: peer_id.to_string(),
            });
            return;
        }
        DmMessage::CallCancel => {
            state.emit(&WasmEvent::CallCancelReceived {
                peer_id: peer_id.to_string(),
            });
            return;
        }
        _ => {}
    }

    if let Some(msg_id) = ack_id_for_inbound_dm(&dm_msg) {
        // Spawn delivery ACK writes so `run_dm_reader` never deadlocks on flow control.
        let ack = DmMessage::Ack { id: msg_id };
        if let Ok(ack_bytes) = serde_json::to_vec(&ack) {
            let send = send.clone();
            spawn_local(async move {
                let _ = write_framed_with_timeout(&send, &ack_bytes, IO_TIMEOUT_MS).await;
            });
        }
    }

    state.emit(&WasmEvent::DmReceived {
        peer_id: peer_id.to_string(),
        message: dm_msg,
    });
}

async fn run_dm_reader(
    state: Rc<NodeState>,
    peer_id: String,
    send: Rc<AsyncMutex<SendStream>>,
    mut recv: RecvStream,
) {
    while let Ok(Some(data)) = read_framed(&mut recv, MAX_DM_FRAME_BYTES).await {
        handle_dm_frame(&state, &peer_id, &send, &data);
    }
}

fn spawn_dm_connection_handler(state: Rc<NodeState>, connection: Connection) {
    let peer_id = connection.remote_id().to_string();
    let stable_id = connection.stable_id();
    spawn_local(async move {
        while let Ok((send, mut recv)) = connection.accept_bi().await {
            let state = state.clone();
            let peer_id = peer_id.clone();
            let conn = connection.clone();
            spawn_local(async move {
                let mut type_buf = [0u8; 1];
                match with_timeout(recv.read_exact(&mut type_buf), IO_TIMEOUT_MS).await {
                    Some(Ok(())) if type_buf[0] == STREAM_DM => {}
                    _ => {
                        let _ = recv.stop(0u32.into());
                        return;
                    }
                }
                let send_slot = state.register_dm_peer(peer_id.clone(), conn, send);
                run_dm_reader(state, peer_id, send_slot, recv).await;
            });
        }
        connection.closed().await;
        state.cleanup_dm_peer(&peer_id, stable_id);
    });
}

fn spawn_accept_loop(state: Rc<NodeState>) {
    spawn_local(async move {
        while let Some(incoming) = state.endpoint.accept().await {
            let state = state.clone();
            spawn_local(async move {
                match incoming.await {
                    Ok(connection) => {
                        let alpn = connection.alpn();
                        if alpn == NAFAQ_DM_ALPN {
                            spawn_dm_connection_handler(state, connection);
                        } else {
                            connection.close(0u32.into(), b"unsupported_alpn");
                        }
                    }
                    Err(e) => {
                        state.emit_error(format!("Incoming connection failed: {e}"));
                    }
                }
            });
        }
    });
}

async fn dial_and_open_dm(
    state: &Rc<NodeState>,
    peer_key: PublicKey,
    relay_url: RelayUrl,
) -> Result<Rc<AsyncMutex<SendStream>>, JsValue> {
    let addr = EndpointAddr::new(peer_key).with_relay_url(relay_url);
    let connection = state
        .endpoint
        .connect(addr, NAFAQ_DM_ALPN)
        .await
        .map_err(|e| JsValue::from_str(&format!("Failed to connect DM peer: {e}")))?;

    let peer_id = connection.remote_id().to_string();
    let stable_id = connection.stable_id();

    let (mut send, recv) = connection
        .open_bi()
        .await
        .map_err(|e| JsValue::from_str(&format!("Failed to open DM stream: {e}")))?;
    match with_timeout(send.write_all(&[STREAM_DM]), IO_TIMEOUT_MS).await {
        Some(Ok(())) => {}
        Some(Err(e)) => {
            connection.close(0u32.into(), b"dm_stream_init_failed");
            return Err(JsValue::from_str(&format!(
                "Failed to write DM stream header: {e}"
            )));
        }
        None => {
            connection.close(0u32.into(), b"dm_stream_init_timeout");
            return Err(JsValue::from_str("Timed out writing DM stream header"));
        }
    }

    let send_slot = state.register_dm_peer(peer_id.clone(), connection.clone(), send);

    // Spawn reader for the stream we opened (receives ACKs and replies).
    let reader_state = state.clone();
    let reader_peer_id = peer_id.clone();
    let reader_send = send_slot.clone();
    spawn_local(async move {
        run_dm_reader(reader_state, reader_peer_id, reader_send, recv).await;
    });

    // Watch connection close so we clean up the peer entry.
    let close_state = state.clone();
    spawn_local(async move {
        connection.closed().await;
        close_state.cleanup_dm_peer(&peer_id, stable_id);
    });

    Ok(send_slot)
}

/// A browser/PWA Iroh 1.6 node speaking Nafaq's DM ALPN and wire format.
#[wasm_bindgen]
pub struct NafaqWasmNode {
    state: Rc<NodeState>,
}

#[wasm_bindgen]
impl NafaqWasmNode {
    /// Starts an Iroh 1.6 endpoint in the browser over Nafaq's relay.
    ///
    /// - `secret_key_hex`: Optional 64-char hex Ed25519 secret key (generated if omitted).
    /// - `relay_url`: Relay URL (e.g. `"https://iroh-relay.sanad.ink"`). No silent n0 fallback.
    /// - `on_event`: JS callback invoked with JSON-serialized `WasmEvent` strings.
    pub async fn start(
        secret_key_hex: Option<String>,
        relay_url: String,
        on_event: Function,
    ) -> Result<NafaqWasmNode, JsValue> {
        let secret_key = parse_or_generate_secret_key(secret_key_hex)?;
        let secret_hex = hex::encode(secret_key.to_bytes());

        let parsed_relay: RelayUrl = relay_url
            .trim()
            .parse()
            .map_err(|e| JsValue::from_str(&format!("Invalid relay_url '{relay_url}': {e}")))?;

        let endpoint = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .alpns(vec![NAFAQ_DM_ALPN.to_vec()])
            .relay_mode(RelayMode::Custom(RelayMap::from(parsed_relay.clone())))
            .secret_key(secret_key)
            .bind()
            .await
            .map_err(|e| JsValue::from_str(&format!("Failed to bind Iroh endpoint: {e}")))?;

        let node_id = endpoint.id().to_string();

        let state = Rc::new(NodeState {
            endpoint: endpoint.clone(),
            node_id: node_id.clone(),
            secret_key_hex: secret_hex,
            relay_url: parsed_relay.clone(),
            on_event,
            dm_peers: RefCell::new(HashMap::new()),
            dial_locks: RefCell::new(HashMap::new()),
            pending_acks: PendingAcks::default(),
        });

        state.emit(&WasmEvent::NodeStarted {
            node_id: node_id.clone(),
            relay_url: parsed_relay.to_string(),
        });

        // Notify JS as soon as the WebSocket relay connection comes online.
        let online_state = state.clone();
        spawn_local(async move {
            online_state.endpoint.online().await;
            online_state.emit(&WasmEvent::RelayReady {
                node_id: online_state.node_id.clone(),
                relay_url: online_state.relay_url.to_string(),
            });
        });

        spawn_accept_loop(state.clone());

        Ok(NafaqWasmNode { state })
    }

    /// Returns this node's canonical hex public key / Iroh EndpointId.
    pub fn node_id(&self) -> String {
        self.state.node_id.clone()
    }

    /// Returns this node's 64-char hex Ed25519 secret key for IndexedDB persistence.
    pub fn secret_key_hex(&self) -> String {
        self.state.secret_key_hex.clone()
    }

    /// Returns the configured relay URL.
    pub fn relay_url(&self) -> String {
        self.state.relay_url.to_string()
    }

    /// Sends a JSON-encoded `DmMessage` to `peer_id` over `nafaq/dm/1`.
    ///
    /// Connects to the peer using `peer_relay_url` (or this node's default relay) if no
    /// live DM stream exists, writes the length-prefixed JSON frame, and awaits `Ack`
    /// when sending a `Text` or `VoiceNote` message carrying an `id`.
    ///
    /// Resolves to a JSON string: `{"status":"delivered"|"sent","acked":bool,"id"?:string}`.
    pub fn send_dm_json(
        &self,
        peer_id: String,
        peer_relay_url: Option<String>,
        dm_message_json: String,
    ) -> Promise {
        let state = self.state.clone();
        future_to_promise(async move {
            let peer_key = canonical_peer_key(&peer_id)?;
            let canonical_id = peer_key.to_string();

            let parsed_msg: DmMessage = serde_json::from_str(&dm_message_json)
                .map_err(|e| JsValue::from_str(&format!("Invalid DmMessage JSON: {e}")))?;

            let payload = serde_json::to_vec(&parsed_msg)
                .map_err(|e| JsValue::from_str(&format!("Failed to serialize DmMessage: {e}")))?;
            if payload.len() > MAX_DM_FRAME_BYTES {
                return Err(JsValue::from_str(&format!(
                    "DM frame exceeds maximum size ({} > {} bytes)",
                    payload.len(),
                    MAX_DM_FRAME_BYTES
                )));
            }

            let target_relay = match peer_relay_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(url) => url
                    .parse::<RelayUrl>()
                    .map_err(|e| JsValue::from_str(&format!("Invalid peer_relay_url '{url}': {e}")))?,
                None => state.relay_url.clone(),
            };

            let ack_id = match &parsed_msg {
                DmMessage::Text { id: Some(id), .. } => Some(id.clone()),
                DmMessage::VoiceNote { id, .. } => Some(id.clone()),
                _ => None,
            };

            let ack_wait = ack_id
                .as_deref()
                .map(|id| state.pending_acks.register(&canonical_id, id));

            // Try existing live stream first; if missing or write fails, coalesce dials
            // under a per-peer lock so concurrent sends share a single dial attempt.
            let mut failed_stable_id = None;
            let write_ok = if let Some((stable_id, send_slot)) = state.get_live_dm_send(&canonical_id) {
                if write_framed_with_timeout(&send_slot, &payload, IO_TIMEOUT_MS)
                    .await
                    .is_ok()
                {
                    true
                } else {
                    failed_stable_id = Some(stable_id);
                    false
                }
            } else {
                false
            };

            if !write_ok {
                let dial_lock = state.dial_lock_for(&canonical_id);
                let send_slot = {
                    let _dial_guard = dial_lock.lock().await;
                    if let Some(failed_id) = failed_stable_id {
                        state.cleanup_dm_peer(&canonical_id, failed_id);
                    }
                    if let Some((_, existing_slot)) = state.get_live_dm_send(&canonical_id) {
                        existing_slot
                    } else {
                        match dial_and_open_dm(&state, peer_key, target_relay).await {
                            Ok(slot) => slot,
                            Err(e) => {
                                if let (Some(id), Some((gen, _))) = (ack_id.as_deref(), ack_wait.as_ref()) {
                                    state.pending_acks.cancel(&canonical_id, id, *gen);
                                }
                                return Err(e);
                            }
                        }
                    }
                };
                if let Err(e) = write_framed_with_timeout(&send_slot, &payload, IO_TIMEOUT_MS).await {
                    if let (Some(id), Some((gen, _))) = (ack_id.as_deref(), ack_wait.as_ref()) {
                        state.pending_acks.cancel(&canonical_id, id, *gen);
                    }
                    return Err(JsValue::from_str(&e));
                }
            }

            let acked = if let Some((gen, rx)) = ack_wait {
                // Wait up to 10s for the peer's Ack frame so send_dm_json never hangs
                // indefinitely against an older or unresponsive peer.
                let received = wait_for_ack(rx, IO_TIMEOUT_MS).await;
                if !received {
                    if let Some(id) = ack_id.as_deref() {
                        state.pending_acks.cancel(&canonical_id, id, gen);
                    }
                }
                received
            } else {
                false
            };

            let result = SendDmResult {
                status: if acked { "delivered" } else { "sent" },
                acked,
                id: ack_id,
            };
            let result_json = serde_json::to_string(&result)
                .unwrap_or_else(|_| r#"{"status":"sent","acked":false}"#.to_string());
            Ok(JsValue::from_str(&result_json))
        })
    }

    /// Returns a JSON snapshot of the live DM connection path (`direct` / `relay` / `none` + RTT)
    /// for `peer_id`. Browser/PWA endpoints always traverse the relay over WebSockets.
    pub fn get_peer_connection_path(&self, peer_id: String) -> String {
        let canonical = peer_id.trim().to_ascii_lowercase();
        let peers = self.state.dm_peers.borrow();
        if let Some(peer) = peers.get(&canonical) {
            if peer.connection.close_reason().is_none() {
                let paths = peer.connection.paths();
                let selected = paths
                    .iter()
                    .find(|p| p.is_selected())
                    .or_else(|| paths.iter().next());
                let (transport, rtt_ms) = match selected {
                    Some(path) => {
                        let transport = if path.remote_addr().is_ip() {
                            "direct"
                        } else {
                            "relay"
                        };
                        (transport, Some(path.stats().rtt.as_millis() as u64))
                    }
                    None => (
                        "relay",
                        peer.connection
                            .rtt(iroh::endpoint::PathId::ZERO)
                            .map(|r| r.as_millis() as u64),
                    ),
                };
                return serde_json::json!({
                    "peerId": canonical,
                    "transport": transport,
                    "rttMs": rtt_ms,
                    "scope": "dm",
                })
                .to_string();
            }
        }
        serde_json::json!({
            "peerId": canonical,
            "transport": "none",
            "rttMs": null,
            "scope": null,
        })
        .to_string()
    }

    /// Gracefully shuts down the Iroh endpoint and closes all active peer connections.
    pub fn shutdown(&self) -> Promise {
        let state = self.state.clone();
        future_to_promise(async move {
            {
                let mut peers = state.dm_peers.borrow_mut();
                for (_, peer) in peers.drain() {
                    peer.connection.close(0u32.into(), b"shutdown");
                }
                state.dial_locks.borrow_mut().clear();
                state.pending_acks.clear();
            }
            state.endpoint.close().await;
            Ok(JsValue::UNDEFINED)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_acks_generation_prevents_stale_cancel_from_deleting_retry() {
        let acks = PendingAcks::default();
        let (gen1, _rx1) = acks.register("peer-a", "msg-1");
        let (gen2, mut rx2) = acks.register("peer-a", "msg-1");
        assert_ne!(gen1, gen2);

        // Attempt 1 timing out must NOT remove Attempt 2's waiter.
        acks.cancel("peer-a", "msg-1", gen1);
        acks.resolve("peer-a", "msg-1");
        assert_eq!(rx2.try_recv(), Ok(Some(())));
    }

    #[test]
    fn voice_note_ack_requires_non_empty_inline_data() {
        let blob_only = DmMessage::VoiceNote {
            id: "v-1".into(),
            hash: "ab".repeat(32),
            mime: "audio/webm".into(),
            size: 1024,
            duration_ms: 2000,
            timestamp: 10,
            data_base64: None,
        };
        assert_eq!(ack_id_for_inbound_dm(&blob_only), None);

        let empty_inline = DmMessage::VoiceNote {
            id: "v-2".into(),
            hash: String::new(),
            mime: "audio/webm".into(),
            size: 0,
            duration_ms: 2000,
            timestamp: 10,
            data_base64: Some(String::new()),
        };
        assert_eq!(ack_id_for_inbound_dm(&empty_inline), None);

        let with_inline = DmMessage::VoiceNote {
            id: "v-3".into(),
            hash: String::new(),
            mime: "audio/webm".into(),
            size: 3,
            duration_ms: 2000,
            timestamp: 10,
            data_base64: Some("AQID".into()),
        };
        assert_eq!(ack_id_for_inbound_dm(&with_inline).as_deref(), Some("v-3"));

        let text = DmMessage::Text {
            content: "hi".into(),
            timestamp: 1,
            id: Some("t-1".into()),
            reply_to_id: None,
            reply_preview: None,
        };
        assert_eq!(ack_id_for_inbound_dm(&text).as_deref(), Some("t-1"));
    }
}
