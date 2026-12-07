use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::{EndpointAddr, PublicKey, RelayUrl, SecretKey};
use iroh_gossip::{Event as GossipEvent, Gossip, GossipReceiver, TopicId};
use sha2::{Digest, Sha512};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

use crate::events::EventBus;
use crate::messages::Event;
use crate::relay_config::resolve_peer_relay;
use crate::storage::Storage;

const DOMAIN_SEPARATOR: &[u8] = b"nafaq-presence-v2\0";

/// Tracks an active gossip subscription to one contact-pair topic. The task is
/// a supervisor that re-subscribes on failure, so the entry stays valid for the
/// lifetime of the contact and is only torn down on `untrack_contact` (or
/// while the app is backgrounded).
struct ContactSubscription {
    task: JoinHandle<()>,
}

impl Drop for ContactSubscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
struct Subscriptions {
    /// Every contact we want presence for (survives background pauses).
    tracked: HashSet<String>,
    /// Live supervisor tasks; empty while paused.
    active: HashMap<String, ContactSubscription>,
    paused: bool,
}

pub struct PresenceManager {
    gossip: Gossip,
    secret_key: SecretKey,
    local_id: PublicKey,
    event_tx: EventBus,
    address_lookup: MemoryLookup,
    /// Contacts' stored relays (`resolve_peer_relay`).
    storage: Storage,
    subscriptions: Arc<Mutex<Subscriptions>>,
    online: Arc<Mutex<HashMap<String, bool>>>,
    recent_neighbor_ups: Arc<Mutex<HashMap<String, Instant>>>,
}

/// Shared state a subscription supervisor reports into.
#[derive(Clone)]
struct SubscriptionSink {
    remote_id: String,
    expected_neighbor: PublicKey,
    event_tx: EventBus,
    online: Arc<Mutex<HashMap<String, bool>>>,
    recent_ups: Arc<Mutex<HashMap<String, Instant>>>,
}

impl PresenceManager {
    pub fn new(
        gossip: Gossip,
        secret_key: SecretKey,
        event_tx: EventBus,
        address_lookup: MemoryLookup,
        storage: Storage,
    ) -> Self {
        Self {
            gossip,
            local_id: secret_key.public(),
            secret_key,
            event_tx,
            address_lookup,
            storage,
            subscriptions: Arc::new(Mutex::new(Subscriptions::default())),
            online: Arc::new(Mutex::new(HashMap::new())),
            recent_neighbor_ups: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Begin tracking presence for a contact. Idempotent.
    pub async fn track_contact(&self, remote_id_str: &str) -> Result<()> {
        let remote_id: PublicKey = remote_id_str
            .trim()
            .to_ascii_lowercase()
            .parse()
            .with_context(|| format!("invalid node id: {remote_id_str}"))?;
        if remote_id == self.local_id {
            return Ok(());
        }
        let key = remote_id.to_string();

        // Check-and-insert under one lock hold: two concurrent calls for the
        // same contact can't both spawn a supervisor.
        let mut subs = self.subscriptions.lock().await;
        subs.tracked.insert(key.clone());
        if subs.paused {
            return Ok(());
        }
        if let Some(existing) = subs.active.get(&key) {
            if !existing.task.is_finished() {
                return Ok(());
            }
            // The supervisor exited unexpectedly (panic): respawn so presence
            // self-heals instead of staying blocked behind a dead entry.
        }
        let task = self.spawn_supervisor(remote_id, false)?;
        subs.active.insert(key, ContactSubscription { task });
        Ok(())
    }

    fn spawn_supervisor(&self, remote_id: PublicKey, resumed: bool) -> Result<JoinHandle<()>> {
        // Teach the endpoint how to dial this peer (its relay) so gossip's
        // bootstrap dial can resolve the bare id.
        self.set_peer_relay(remote_id, resolve_peer_relay(&self.storage, &remote_id.to_string()));

        let topic = derive_topic(&self.secret_key, &remote_id)?;
        let gossip = self.gossip.clone();
        let sink = SubscriptionSink {
            remote_id: remote_id.to_string(),
            expected_neighbor: remote_id,
            event_tx: self.event_tx.clone(),
            online: self.online.clone(),
            recent_ups: self.recent_neighbor_ups.clone(),
        };
        Ok(tokio::spawn(supervise_subscription(gossip, topic, sink, resumed)))
    }

    /// Points dials of the bare `remote_id` at `relay`, replacing (not
    /// merging with) what was known so a relay the peer left doesn't linger.
    pub fn set_peer_relay(&self, remote_id: PublicKey, relay: RelayUrl) {
        set_lookup_relay(&self.address_lookup, remote_id, relay);
    }

    /// Stop tracking presence for a contact. Idempotent.
    pub async fn untrack_contact(&self, remote_id_str: &str) {
        let key = crate::connection::canonical_node_id(remote_id_str)
            .unwrap_or_else(|| remote_id_str.to_string());
        let removed = {
            let mut subs = self.subscriptions.lock().await;
            subs.tracked.remove(&key);
            subs.active.remove(&key)
        };
        drop(removed); // aborts task via Drop

        let was_known = self.online.lock().await.remove(&key).is_some();
        if was_known {
            self.event_tx.send(Event::PresenceChanged {
                peer_id: key.clone(),
                online: false,
            });
        }
        self.recent_neighbor_ups.lock().await.remove(&key);
    }

    /// Pauses (background) or resumes (foreground) presence gossip. While
    /// paused every contact-pair topic is left, so a backgrounded mobile app
    /// stops churning the radio; the tracked set is kept and re-joined on
    /// resume. Idempotent.
    pub async fn set_foreground(&self, foreground: bool) {
        let mut subs = self.subscriptions.lock().await;
        if foreground {
            if !subs.paused {
                return;
            }
            subs.paused = false;
            let tracked: Vec<String> = subs.tracked.iter().cloned().collect();
            for key in tracked {
                let Ok(remote_id) = key.parse::<PublicKey>() else {
                    continue;
                };
                match self.spawn_supervisor(remote_id, true) {
                    Ok(task) => {
                        subs.active.insert(key, ContactSubscription { task });
                    }
                    Err(e) => tracing::warn!("presence resume failed for {key}: {e}"),
                }
            }
        } else {
            if subs.paused {
                return;
            }
            subs.paused = true;
            subs.active.clear();
        }
    }

    #[cfg(test)]
    pub async fn is_paused(&self) -> bool {
        self.subscriptions.lock().await.paused
    }

    #[cfg(test)]
    pub async fn active_subscription_count(&self) -> usize {
        self.subscriptions.lock().await.active.len()
    }

    /// Snapshot of current online state, for frontend hydration.
    pub async fn snapshot(&self) -> HashMap<String, bool> {
        self.online.lock().await.clone()
    }

    /// Returns the Instant of the most recent `NeighborUp` that indicates the
    /// peer (re)joined. Used to detect connection entries that pre-date a
    /// remote restart.
    pub async fn last_neighbor_up(&self, remote_id_str: &str) -> Option<Instant> {
        self.recent_neighbor_ups
            .lock()
            .await
            .get(remote_id_str)
            .copied()
    }
}

fn set_lookup_relay(lookup: &MemoryLookup, remote_id: PublicKey, relay: RelayUrl) {
    lookup.set_endpoint_info(EndpointAddr::new(remote_id).with_relay_url(relay));
}

/// Supervises a single contact-pair subscription: subscribes, runs the event
/// loop until the stream errors/lags/ends, then re-subscribes with backoff.
/// Runs until aborted (untrack / background).
///
/// Every re-subscription is caused locally (our gossip lagged or errored, or
/// we resumed from background), so the `NeighborUp` that follows it says
/// nothing about the *peer* having restarted: it must not be recorded as a
/// rejoin, or healthy call/DM connections would be evicted as stale.
async fn supervise_subscription(gossip: Gossip, topic: TopicId, sink: SubscriptionSink, resumed: bool) {
    let mut backoff = Duration::from_secs(1);
    let mut local_resubscribe = resumed;
    loop {
        let mut lagged = false;
        match gossip.subscribe(topic, vec![sink.expected_neighbor]).await {
            Ok(gossip_topic) => {
                backoff = Duration::from_secs(1);
                // The sender half must stay alive for the duration of the inner
                // loop to keep the subscription open; we never broadcast on it.
                let (sender, receiver) = gossip_topic.split();
                lagged = run_subscription_loop(&sink, receiver, local_resubscribe).await;
                drop(sender);
            }
            Err(e) => {
                tracing::warn!("gossip presence subscribe failed for {}: {e}", sink.remote_id);
            }
        }
        local_resubscribe = true;
        if lagged {
            // Our own receiver fell behind; the peer's state is unknown but
            // most likely unchanged. Re-subscribe right away without flapping
            // it offline.
            continue;
        }
        // Detached from the mesh until the next subscribe succeeds: fail safe
        // by reporting the peer offline rather than leaving a stale "online".
        set_online(&sink, false).await;
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

async fn set_online(sink: &SubscriptionSink, online: bool) {
    let changed = {
        let mut map = sink.online.lock().await;
        map.insert(sink.remote_id.clone(), online) != Some(online)
    };
    if changed {
        sink.event_tx.send(Event::PresenceChanged {
            peer_id: sink.remote_id.clone(),
            online,
        });
    }
}

/// Returns `true` if the loop ended because our receiver lagged.
async fn run_subscription_loop(
    sink: &SubscriptionSink,
    mut receiver: GossipReceiver,
    mut suppress_rejoin_signal: bool,
) -> bool {
    while let Some(event_result) = receiver.next().await {
        match event_result {
            Ok(GossipEvent::NeighborUp(id)) => {
                if id != sink.expected_neighbor {
                    // Only the two key holders can derive the topic; ignore
                    // anything else defensively.
                    tracing::warn!(
                        "unexpected neighbor {id} on pair-topic with {}; ignoring",
                        sink.remote_id
                    );
                    continue;
                }
                if suppress_rejoin_signal {
                    suppress_rejoin_signal = false;
                } else {
                    sink.recent_ups
                        .lock()
                        .await
                        .insert(sink.remote_id.clone(), Instant::now());
                }
                set_online(sink, true).await;
            }
            Ok(GossipEvent::NeighborDown(id)) => {
                if id == sink.expected_neighbor {
                    // After a real down, the next up is a genuine rejoin.
                    suppress_rejoin_signal = false;
                    set_online(sink, false).await;
                }
            }
            Ok(GossipEvent::Received(_)) => {
                // No message-level payload yet; reserved for future use.
            }
            Ok(GossipEvent::Lagged) => {
                tracing::warn!(
                    "gossip presence stream lagged for {}; resubscribing",
                    sink.remote_id
                );
                return true;
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("gossip presence stream error for {}: {e}", sink.remote_id);
                return false;
            }
        }
    }
    false
}

/// X25519 static secret for an iroh (Ed25519) secret key, derived the
/// standard way: the first half of SHA-512(seed) (clamped by `x25519`).
fn x25519_secret(secret: &SecretKey) -> Zeroizing<[u8; 32]> {
    let seed = Zeroizing::new(secret.to_bytes());
    let digest = Sha512::digest(seed.as_slice());
    let mut scalar = Zeroizing::new([0u8; 32]);
    scalar.copy_from_slice(&digest[..32]);
    scalar
}

/// X25519 public key (Montgomery u-coordinate) for an iroh public key.
fn x25519_public(public: &PublicKey) -> Result<[u8; 32]> {
    let verifying = ed25519_dalek::VerifyingKey::from_bytes(public.as_bytes())
        .map_err(|e| anyhow!("invalid ed25519 public key: {e}"))?;
    Ok(verifying.to_montgomery().to_bytes())
}

/// Derive the private presence topic shared by `local` and `remote`:
/// `blake3("nafaq-presence-v2\0" || X25519(local, remote))`. Symmetric (both
/// ends compute the same Diffie-Hellman secret), and — unlike hashing the two
/// public keys — a third party who knows both ids can't derive it, so it
/// can't join the topic to watch when two contacts are online.
fn derive_topic(local: &SecretKey, remote: &PublicKey) -> Result<TopicId> {
    let shared = Zeroizing::new(x25519_dalek::x25519(*x25519_secret(local), x25519_public(remote)?));
    if shared.iter().all(|b| *b == 0) {
        return Err(anyhow!("degenerate presence key agreement with {remote}"));
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(DOMAIN_SEPARATOR);
    hasher.update(shared.as_slice());
    Ok(TopicId::from_bytes(*hasher.finalize().as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ecdh_topic_is_symmetric_between_the_two_key_holders() {
        let a = SecretKey::generate();
        let b = SecretKey::generate();
        assert_eq!(
            derive_topic(&a, &b.public()).unwrap(),
            derive_topic(&b, &a.public()).unwrap()
        );
    }

    #[test]
    fn ecdh_topic_differs_per_pair() {
        let a = SecretKey::generate();
        let b = SecretKey::generate();
        let c = SecretKey::generate();
        assert_ne!(
            derive_topic(&a, &b.public()).unwrap(),
            derive_topic(&a, &c.public()).unwrap()
        );
    }

    #[test]
    fn third_party_knowing_both_public_keys_cannot_derive_the_topic() {
        let a = SecretKey::generate();
        let b = SecretKey::generate();
        let eve = SecretKey::generate();
        let topic = derive_topic(&a, &b.public()).unwrap();
        // The old (v1) public derivation: hash of the sorted public keys.
        let (pa, pb) = (a.public(), b.public());
        let (low, high) = if pa.as_bytes() <= pb.as_bytes() {
            (pa.as_bytes(), pb.as_bytes())
        } else {
            (pb.as_bytes(), pa.as_bytes())
        };
        let mut public_hash = blake3::Hasher::new();
        public_hash.update(b"nafaq-presence-v1");
        public_hash.update(&[0u8]);
        public_hash.update(low);
        public_hash.update(high);
        assert_ne!(topic, TopicId::from_bytes(*public_hash.finalize().as_bytes()));
        // Eve combining her own key with either public key lands elsewhere.
        assert_ne!(topic, derive_topic(&eve, &pa).unwrap());
        assert_ne!(topic, derive_topic(&eve, &pb).unwrap());
    }

    #[test]
    fn peer_relay_update_replaces_the_old_relay() {
        let lookup = MemoryLookup::new();
        let peer = SecretKey::generate().public();
        let old: RelayUrl = "https://old.example.com".parse().unwrap();
        let new: RelayUrl = "https://new.example.com".parse().unwrap();
        set_lookup_relay(&lookup, peer, old);
        set_lookup_relay(&lookup, peer, new.clone());
        let relays: Vec<RelayUrl> = lookup.get_endpoint_info(peer).unwrap().relay_urls().cloned().collect();
        assert_eq!(relays, vec![new]);
    }

    #[test]
    fn x25519_conversion_matches_dalek_reference() {
        // The Montgomery form of our public key must equal X25519(secret, base).
        let sk = SecretKey::generate();
        let mut base = [0u8; 32];
        base[0] = 9;
        assert_eq!(
            x25519_dalek::x25519(*x25519_secret(&sk), base),
            x25519_public(&sk.public()).unwrap()
        );
    }
}
