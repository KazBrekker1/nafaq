//! The restartable network node: endpoint, router, connection manager,
//! presence, blobs and their background tasks. Owned by
//! `AppState::runtime` behind an `RwLock<Option<_>>`, so the app can boot
//! without one (identity recovery) and swap it live after an identity
//! import/reset.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Result;
use iroh::protocol::Router;
use iroh::SecretKey;
use iroh_gossip::Gossip;
use tokio::sync::{broadcast, mpsc, Mutex, Notify};
use tokio::task::JoinHandle;

use crate::blobs::BlobsService;
use crate::codec::{AudioCodecState, VideoCodecState};
use crate::connection::ConnectionManager;
use crate::events::EventBus;
use crate::media_pipeline::sync_layer_demand;
use crate::media_ws::MediaWsServer;
use crate::messages::{AudioPacket, ControlAction, Event, RelayStatusKind, VideoPacket};
use crate::presence::PresenceManager;
use crate::protocol::{NafaqDmProtocol, NafaqProtocol};
use crate::relay_config::{self, ActiveRelay, SavedRelay, SharedRelay};
use crate::storage::Storage;
use crate::{node, quality, relay};

/// Cheap, cloneable handles commands use.
#[derive(Clone)]
pub struct NodeHandles {
    pub endpoint: iroh::Endpoint,
    pub conn_manager: Arc<ConnectionManager>,
    pub presence: Arc<PresenceManager>,
    pub blobs: BlobsService,
    pub latest_ticket: Arc<Mutex<Option<String>>>,
    pub relay_status: Arc<Mutex<RelayStatusKind>>,
    pub relay_retry_notify: Arc<Notify>,
    /// The relay the endpoint is homed on (hot-swapped by `switch_relay`).
    pub relay: SharedRelay,
}

pub struct NodeRuntime {
    pub handles: NodeHandles,
    pub router: Router,
    tasks: Vec<JoinHandle<()>>,
}

/// Long-lived app pieces a node runtime plugs into.
#[derive(Clone)]
pub struct RuntimeDeps {
    pub storage: Storage,
    pub ui_events: broadcast::Sender<Event>,
    pub audio_media_tx: broadcast::Sender<AudioPacket>,
    pub video_media_tx: broadcast::Sender<VideoPacket>,
    pub audio_codec: Arc<AudioCodecState>,
    pub video_codec: Arc<VideoCodecState>,
    pub media_ws: Option<Arc<MediaWsServer>>,
    /// `None` = in-memory blob store (tests).
    pub blobs_dir: Option<PathBuf>,
}

const ENDPOINT_INIT_ATTEMPTS: u32 = 3;

impl NodeRuntime {
    /// Binds the endpoint (with a few retries — most bind failures are
    /// transient), wires the router and spawns the node's background tasks.
    pub async fn start(deps: &RuntimeDeps, secret_key: SecretKey) -> Result<Self> {
        let active_relay = ActiveRelay::load(&deps.storage);
        let mut last_err = None;
        let mut nafaq_endpoint = None;
        for attempt in 1..=ENDPOINT_INIT_ATTEMPTS {
            match node::create_endpoint_with_key(secret_key.clone(), active_relay.relay_config()).await {
                Ok(ep) => {
                    nafaq_endpoint = Some(ep);
                    break;
                }
                Err(e) => {
                    tracing::warn!(
                        "Iroh endpoint init attempt {attempt}/{ENDPOINT_INIT_ATTEMPTS} failed: {e}"
                    );
                    last_err = Some(e);
                    if attempt < ENDPOINT_INIT_ATTEMPTS {
                        tokio::time::sleep(Duration::from_millis(500 * attempt as u64)).await;
                    }
                }
            }
        }
        let Some(node::NafaqEndpoint {
            endpoint,
            address_lookup,
        }) = nafaq_endpoint
        else {
            return Err(last_err.unwrap_or_else(|| anyhow::anyhow!("endpoint init failed")));
        };
        tracing::info!("Node ID: {}", endpoint.id());

        let blobs = match &deps.blobs_dir {
            Some(dir) => match BlobsService::open_fs(dir).await {
                Ok(blobs) => blobs,
                Err(e) => {
                    tracing::error!("blob store unavailable, file transfer is memory-only: {e}");
                    BlobsService::open_mem()
                }
            },
            None => BlobsService::open_mem(),
        };

        let (bus, internal_rx) = EventBus::with_ui(deps.ui_events.clone());
        let latest_ticket = Arc::new(Mutex::new(None));
        let relay_status = Arc::new(Mutex::new(RelayStatusKind::Starting));
        let relay_retry_notify = Arc::new(Notify::new());
        let relay: SharedRelay = Arc::new(RwLock::new(active_relay));

        let conn_manager = Arc::new(ConnectionManager::new(
            bus.clone(),
            deps.audio_media_tx.clone(),
            deps.video_media_tx.clone(),
            latest_ticket.clone(),
            deps.storage.clone(),
        ));
        conn_manager.set_endpoint(endpoint.clone());
        let voice_notes_dir = deps
            .blobs_dir
            .as_ref()
            .and_then(|d| d.parent().map(|p| p.join("voice_notes")))
            .unwrap_or_else(|| std::env::temp_dir().join("nafaq-voice-notes"));
        conn_manager.set_blobs(blobs.clone(), voice_notes_dir);

        let gossip = Gossip::builder().spawn(endpoint.clone());
        let presence = Arc::new(PresenceManager::new(
            gossip.clone(),
            secret_key.clone(),
            bus.clone(),
            address_lookup,
            deps.storage.clone(),
        ));
        conn_manager.set_presence(presence.clone());

        let router = Router::builder(endpoint.clone())
            .accept(node::NAFAQ_ALPN, NafaqProtocol::new(conn_manager.clone()))
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(conn_manager.clone()))
            .accept(iroh_gossip::ALPN, gossip)
            .accept(iroh_blobs::ALPN, blobs.authorized_protocol(deps.storage.clone()))
            .spawn();

        let mut tasks = Vec::new();
        tasks.push(spawn_internal_dispatcher(
            internal_rx,
            DispatcherDeps {
                conn_manager: conn_manager.clone(),
                media_ws: deps.media_ws.clone(),
                audio_codec: Some(deps.audio_codec.clone()),
                relay: Some(relay.clone()),
            },
        ));
        tasks.push(tokio::spawn(relay::monitor_relay(
            endpoint.clone(),
            relay.clone(),
            latest_ticket.clone(),
            relay_status.clone(),
            bus.clone(),
            relay_retry_notify.clone(),
        )));
        tasks.push(spawn_quality_loop(
            conn_manager.clone(),
            deps.video_codec.clone(),
            deps.media_ws.clone(),
            bus.clone(),
        ));
        tasks.push(spawn_liveness_loop(conn_manager.clone()));

        // Presence for every non-blocked contact.
        let contacts = deps.storage.list_contacts().unwrap_or_default();
        let presence_for_bootstrap = presence.clone();
        tasks.push(tokio::spawn(async move {
            for contact in contacts.into_iter().filter(|c| !c.blocked) {
                if let Err(e) = presence_for_bootstrap.track_contact(&contact.node_id).await {
                    tracing::warn!("presence track failed for {}: {e}", contact.node_id);
                }
            }
        }));

        Ok(Self {
            handles: NodeHandles {
                endpoint,
                conn_manager,
                presence,
                blobs,
                latest_ticket,
                relay_status,
                relay_retry_notify,
                relay,
            },
            router,
            tasks,
        })
    }

    /// Stops background tasks and closes the router + endpoint gracefully
    /// (peers get CONNECTION_CLOSE instead of waiting out an idle timeout).
    pub async fn shutdown(self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Err(e) = self.router.shutdown().await {
            tracing::debug!("router shutdown: {e}");
        }
        self.handles.endpoint.close().await;
        self.handles.blobs.shutdown().await;
    }
}

impl NodeHandles {
    /// Hot-swaps the home relay without restarting the node. The new relay
    /// joins the relay map first and connected contacts hear about it
    /// before the old one is dropped, so nobody is left dialing a relay we
    /// already left.
    pub async fn switch_relay(&self, storage: &Storage, preset: &SavedRelay) -> Result<()> {
        if self.conn_manager.in_call().await {
            anyhow::bail!("Can't switch relays during a call");
        }
        let next = ActiveRelay::from_preset(preset)?;
        let new_url = next.url.clone();
        let old_url = relay_config::read_relay(&self.relay).url;
        self.endpoint
            .insert_relay(new_url.clone(), Arc::new(next.relay_config()))
            .await;
        // Published before the broadcast so a DM that connects meanwhile
        // (dispatcher `DmConnected`) also announces the new relay.
        *relay_config::write_relay(&self.relay) = next;
        self.conn_manager
            .broadcast_relay_update(&relay_config::display_url(&new_url))
            .await;
        if old_url != new_url {
            self.endpoint.remove_relay(&old_url).await;
        }
        relay_config::set_active_relay_id(storage, &preset.id)?;
        self.relay_retry_notify.notify_one();
        tracing::info!("Switched relay to {}", relay_config::display_url(&new_url));
        Ok(())
    }
}

pub struct DispatcherDeps {
    pub conn_manager: Arc<ConnectionManager>,
    pub media_ws: Option<Arc<MediaWsServer>>,
    pub audio_codec: Option<Arc<AudioCodecState>>,
    /// Announced to every trusted contact whose DM connects.
    pub relay: Option<SharedRelay>,
}

/// Reacts to the internal (lossless) event channel: mesh announces, video
/// layer/keyframe requests, re-announce on ticket refresh, decoder cleanup on
/// disconnect, outbox flush when a peer becomes reachable.
pub fn spawn_internal_dispatcher(
    mut rx: mpsc::UnboundedReceiver<Event>,
    deps: DispatcherDeps,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let conn = deps.conn_manager;
        while let Some(event) = rx.recv().await {
            match event {
                // A newcomer needs a keyframe (its entry starts with one
                // pending); a departure may leave a layer unwatched.
                Event::PeerConnected { .. } => {
                    if let Some(ws) = &deps.media_ws {
                        sync_layer_demand(&conn, ws, false).await;
                    }
                }
                Event::PeerDisconnected { peer_id } => {
                    if let Some(codec) = &deps.audio_codec {
                        codec.remove_peer_decoders(&peer_id).await;
                    }
                    if let Some(ws) = &deps.media_ws {
                        sync_layer_demand(&conn, ws, false).await;
                    }
                }
                Event::ControlReceived { peer_id, action } => match action {
                    ControlAction::PeerAnnounce {
                        peer_id: announced_id,
                        ticket,
                    } => {
                        // Off the dispatcher: relaying waits on control writes.
                        let conn = conn.clone();
                        tokio::spawn(async move {
                            conn.handle_peer_announce(&peer_id, announced_id, ticket).await;
                        });
                    }
                    ControlAction::VideoQualityRequest { layer } => {
                        conn.set_peer_video_layer(&peer_id, layer).await;
                        if let Some(ws) = &deps.media_ws {
                            sync_layer_demand(&conn, ws, false).await;
                        }
                    }
                    ControlAction::KeyframeRequest { layer } => {
                        if conn.request_peer_keyframe(&peer_id, layer).await {
                            if let Some(ws) = &deps.media_ws {
                                sync_layer_demand(&conn, ws, false).await;
                            }
                        }
                    }
                    ControlAction::PerPeerQualityBps { .. } => {
                        // Deliberately ignored: a remote peer must not be able
                        // to steer our encoder bitrate.
                    }
                    _ => {}
                },
                Event::TicketRefreshed { ticket } => {
                    let conn = conn.clone();
                    tokio::spawn(async move { conn.send_self_announce_to_all(ticket).await });
                }
                Event::DmConnected { peer_id } => {
                    if let Some(relay) = &deps.relay {
                        let url = relay_config::display_url(&relay_config::read_relay(relay).url);
                        let conn = conn.clone();
                        let peer_id = peer_id.clone();
                        tokio::spawn(async move { conn.send_relay_update(&peer_id, url).await });
                    }
                    conn.spawn_outbox_flush(peer_id);
                }
                Event::PresenceChanged { peer_id, online: true } => {
                    conn.spawn_outbox_flush(peer_id);
                }
                _ => {}
            }
        }
    })
}

/// Every second: per-peer congestion levels → each peer's layer cap, the
/// High encoder's rate, and the client's layer demand.
fn spawn_quality_loop(
    conn: Arc<ConnectionManager>,
    video_codec: Arc<VideoCodecState>,
    media_ws: Option<Arc<MediaWsServer>>,
    bus: EventBus,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // lost_packets from path stats is cumulative over the connection
        // lifetime; congestion must be judged on the per-tick delta.
        let mut last_lost: std::collections::HashMap<String, u64> = Default::default();
        let mut controller = quality::SendQualityController::new();
        let mut last_level: Option<u8> = None;
        loop {
            interval.tick().await;
            let snapshot = conn.snapshot_network_stats().await;
            let mut dropped = conn.take_dropped_video_frames().await;
            let mut seen: HashSet<String> = HashSet::with_capacity(snapshot.len());
            let mut signals = Vec::with_capacity(snapshot.len());
            for stats in snapshot {
                seen.insert(stats.peer_id.clone());
                let prev = last_lost
                    .insert(stats.peer_id.clone(), stats.lost_packets)
                    .unwrap_or(stats.lost_packets);
                signals.push((
                    stats.peer_id.clone(),
                    quality::PeerSignal {
                        rtt_ms: stats.rtt_ms,
                        lost_packets: stats.lost_packets.saturating_sub(prev),
                        dropped_video_frames: dropped.remove(&stats.peer_id).unwrap_or_default(),
                        path_key: stats.path_key,
                    },
                ));
            }
            last_lost.retain(|peer_id, _| seen.contains(peer_id));

            let levels = controller.tick(&signals);
            let level = conn.apply_congestion_levels(&levels).await;
            if let Some(ws) = &media_ws {
                sync_layer_demand(&conn, ws, false).await;
            }
            if last_level != Some(level) {
                last_level = Some(level);
                bus.send(Event::SendQualityChanged { level });
            }
            if let Some(encoder) = video_codec.encoder.lock().await.as_mut() {
                let target = quality::apply_level(
                    quality::VideoProfile {
                        bitrate_bps: encoder.base_bitrate_bps(),
                        fps: encoder.base_fps().round() as u32,
                        max_width: 0,
                        max_height: 0,
                    },
                    level,
                );
                encoder.set_runtime_rate(target.bitrate_bps, target.fps as f32);
            }
        }
    })
}

fn spawn_liveness_loop(conn: Arc<ConnectionManager>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            conn.send_heartbeat_to_all().await;
            conn.maintain_peer_liveness().await;
            // Same 5 s cadence: what this end sent/received, for "no media"
            // reports (compare with the other end's log).
            let summary = crate::media_stats::take_summary();
            let peers = conn.peer_count().await;
            if peers > 0 {
                tracing::info!("media peers={peers} {summary}");
            }
        }
    })
}
