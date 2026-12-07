#![cfg(test)]

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use iroh::protocol::Router;
use iroh::{Endpoint, SecretKey};
use iroh_gossip::Gossip;
use tokio::sync::{broadcast, Mutex};

use crate::blobs::BlobsService;
use crate::connection::ConnectionManager;
use crate::events::EventBus;
use crate::messages::{AudioPacket, Event, VideoPacket};
use crate::node;
use crate::presence::PresenceManager;
use crate::protocol::{NafaqDmProtocol, NafaqProtocol};
use crate::runtime::{spawn_internal_dispatcher, DispatcherDeps};
use crate::storage::Storage;

/// A self-contained nafaq node: endpoint, connection manager, presence manager,
/// router with all three ALPNs (call, DM, gossip), and the event broadcast
/// channel. Mirrors the production lifecycle in `lib.rs` so scenario tests
/// exercise the same code paths as the running app — including the
/// PeerAnnounce/TicketRefreshed control dispatcher that `lib.rs` spawns
/// alongside the Tauri app (see `lib.rs`'s "Spawn PeerAnnounce +
/// VideoQualityRequest handler" task). Without that dispatcher, a received
/// `ControlAction::PeerAnnounce` would just sit in the event broadcast
/// unactioned and the mesh would never self-connect.
pub struct TestNode {
    pub endpoint: Endpoint,
    pub mgr: Arc<ConnectionManager>,
    pub presence: Arc<PresenceManager>,
    pub router: Router,
    pub event_tx: broadcast::Sender<Event>,
    pub secret_key: SecretKey,
    pub storage: Storage,
    pub blobs: BlobsService,
    /// Mirrors `AppState::latest_ticket` — the ticket this node hands out
    /// when it acts as a call host. Set it via [`TestNode::create_call_ticket`].
    pub latest_ticket: Arc<Mutex<Option<String>>>,
    /// Inbound media from peers (what the media forwarders consume in prod).
    pub audio_tx: broadcast::Sender<AudioPacket>,
    pub video_tx: broadcast::Sender<VideoPacket>,
}

impl TestNode {
    pub async fn new() -> Result<Self> {
        let key = SecretKey::generate();
        Self::with_key(key).await
    }

    pub async fn with_key(secret_key: SecretKey) -> Result<Self> {
        Self::with_key_and_storage(secret_key, Storage::open_in_memory()?).await
    }

    /// `storage` survives a simulated restart when the caller reuses it.
    pub async fn with_key_and_storage(secret_key: SecretKey, storage: Storage) -> Result<Self> {
        let node::NafaqEndpoint {
            endpoint,
            address_lookup,
        } = node::create_endpoint_with_key(secret_key.clone(), node::default_relay_config()).await?;
        node::wait_until_home_relay(&endpoint).await;

        let (event_tx, _) = broadcast::channel::<Event>(crate::events::UI_EVENT_CAPACITY);
        let (bus, internal_rx) = EventBus::with_ui(event_tx.clone());
        let (audio_tx, _) = broadcast::channel::<AudioPacket>(64);
        let (video_tx, _) = broadcast::channel::<VideoPacket>(64);

        let latest_ticket = Arc::new(Mutex::new(None));
        let mgr = Arc::new(ConnectionManager::new(
            bus.clone(),
            audio_tx.clone(),
            video_tx.clone(),
            latest_ticket.clone(),
            storage.clone(),
        ));
        mgr.set_endpoint(endpoint.clone());

        let gossip = Gossip::builder().spawn(endpoint.clone());
        let presence = Arc::new(PresenceManager::new(
            gossip.clone(),
            secret_key.clone(),
            bus.clone(),
            address_lookup,
            storage.clone(),
        ));
        mgr.set_presence(presence.clone());

        let blobs = BlobsService::open_mem();
        let router = Router::builder(endpoint.clone())
            .accept(node::NAFAQ_ALPN, NafaqProtocol::new(mgr.clone()))
            .accept(node::NAFAQ_DM_ALPN, NafaqDmProtocol::new(mgr.clone()))
            .accept(iroh_gossip::ALPN, gossip)
            .accept(iroh_blobs::ALPN, blobs.protocol())
            .spawn();

        // The same internal dispatcher production runs (runtime.rs): mesh
        // announces, ticket re-announce, outbox flush.
        spawn_internal_dispatcher(
            internal_rx,
            DispatcherDeps {
                conn_manager: mgr.clone(),
                media_ws: None,
                audio_codec: None,
                relay: None,
            },
        );

        Ok(Self {
            endpoint,
            mgr,
            presence,
            router,
            event_tx,
            secret_key,
            storage,
            blobs,
            latest_ticket,
            audio_tx,
            video_tx,
        })
    }

    pub fn node_id_str(&self) -> String {
        self.endpoint.id().to_string()
    }

    /// Trusts `peer_id` (adds it as a contact in this node's storage).
    pub fn add_contact(&self, peer_id: &str) {
        self.storage
            .upsert_contact(&crate::messages::Contact {
                node_id: peer_id.to_string(),
                display_name: peer_id[..8].to_string(),
                added_at: 0,
                last_seen: 0,
                source: crate::messages::ContactSource::Manual,
                blocked: false,
                relay_url: None,
                relay_updated_at: None,
            })
            .expect("contact upsert");
    }

    /// Mirrors `commands::create_call`: declares this node ready to accept
    /// inbound call dials, then generates (or reuses) this node's own
    /// shareable ticket, stores it as `latest_ticket`, and — if it changed —
    /// emits `TicketRefreshed` so the control dispatcher re-announces this
    /// node to any peers it's already connected to. Call this before another
    /// node joins so the mesh can learn (and later relay) this node's
    /// address.
    pub async fn create_call_ticket(&self) -> Result<String> {
        // Must be set before the ticket is handed out, mirroring
        // commands::create_call — otherwise setup_connection rejects any
        // inbound call dial (including a mesh auto-dial) for this node.
        self.mgr.set_call_session_active(true);

        if let Some(ticket) = self.latest_ticket.lock().await.clone() {
            return Ok(ticket);
        }

        let ticket = node::generate_ticket_when_online(&self.endpoint).await?;

        let mut latest_ticket = self.latest_ticket.lock().await;
        if latest_ticket.as_deref() != Some(ticket.as_str()) {
            *latest_ticket = Some(ticket.clone());
            drop(latest_ticket);
            self.mgr.event_bus().send(Event::TicketRefreshed {
                ticket: ticket.clone(),
            });
        }

        Ok(ticket)
    }

    /// Graceful shutdown — sends QUIC CONNECTION_CLOSE frames. Mirrors a clean
    /// app quit. Use this when you want the remote side to learn promptly.
    pub async fn shutdown_graceful(self) {
        let _ = self.router.shutdown().await;
        self.endpoint.close().await;
    }
}

/// Tests that talk to the real project relay open several endpoints each;
/// with libtest's default parallelism the relay sees dozens of fresh
/// endpoints at once and tests time out waiting for relay addresses. Every
/// relay-using test holds one of these permits for its duration.
const MAX_CONCURRENT_NETWORK_TESTS: usize = 3;
static NETWORK_TEST_PERMITS: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(MAX_CONCURRENT_NETWORK_TESTS));

pub async fn network_permit() -> tokio::sync::SemaphorePermit<'static> {
    NETWORK_TEST_PERMITS
        .acquire()
        .await
        .expect("network test semaphore is never closed")
}

/// Wait for an event matching `pred` on `rx`. Returns `Some(event)` if one
/// arrives within `dur`, `None` otherwise. Tolerates broadcast lag (continues
/// listening rather than failing).
pub async fn wait_for_event<F>(
    rx: &mut broadcast::Receiver<Event>,
    dur: Duration,
    mut pred: F,
) -> Option<Event>
where
    F: FnMut(&Event) -> bool,
{
    tokio::time::timeout(dur, async {
        loop {
            match rx.recv().await {
                Ok(e) if pred(&e) => return Some(e),
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
    .await
    .ok()
    .flatten()
}
