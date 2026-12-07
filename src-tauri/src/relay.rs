use std::sync::Arc;
use std::time::Duration;

use iroh::{Endpoint, EndpointAddr, RelayUrl, TransportAddr, Watcher};
use iroh_relay::http::ProtocolVersion;
use iroh_tickets::endpoint::EndpointTicket;
use iroh_tickets::Ticket;
use tokio::sync::{Mutex, Notify};

use crate::events::EventBus;
use crate::messages::{Event, RelayStatusKind};
use crate::relay_config::{display_url, read_relay, relay_handshake, write_relay, ActiveRelay, SharedRelay};

const ONLINE_TIMEOUT: Duration = Duration::from_secs(10);
const CHECK_INTERVAL: Duration = Duration::from_secs(15);
const INITIAL_RETRY_BACKOFF: Duration = Duration::from_secs(2);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(60);

/// A ticket is only worth handing out once it carries a relay address: local
/// interface addresses alone are undialable for anyone outside our LAN.
pub fn ticket_available(addr: &EndpointAddr) -> bool {
    addr.addrs
        .iter()
        .any(|transport| matches!(transport, TransportAddr::Relay(_)))
}

pub async fn monitor_relay(
    endpoint: Endpoint,
    relay: SharedRelay,
    latest_ticket: Arc<Mutex<Option<String>>>,
    relay_status: Arc<Mutex<RelayStatusKind>>,
    event_tx: EventBus,
    retry_notify: Arc<Notify>,
) {
    let mut publisher = StatusPublisher {
        node_id: endpoint.id().to_string(),
        relay: relay.clone(),
        relay_status,
        event_tx: event_tx.clone(),
        last: None,
    };
    let mut consecutive_failures = 0_u32;
    let mut retry_backoff = INITIAL_RETRY_BACKOFF;
    let mut rtt_measured_for: Option<RelayUrl> = None;
    // Re-check as soon as the home relay connects or drops instead of waiting
    // out the poll/backoff timer: a slow first connect used to leave the app
    // "not ready" (no ticket, calls blocked) for up to a minute after the
    // relay was actually up.
    let mut relay_watch = endpoint.home_relay_status();

    let initial_url = read_relay(&relay).url;
    publisher
        .publish(
            RelayStatusKind::Connecting,
            false,
            Some(format!("Connecting to relay {}", display_url(&initial_url))),
        )
        .await;

    loop {
        let active = read_relay(&relay);
        match check_relay(&endpoint, &active.url).await {
            Ok(ticket) => {
                consecutive_failures = 0;
                retry_backoff = INITIAL_RETRY_BACKOFF;
                refresh_ticket(&latest_ticket, &event_tx, ticket).await;
                publisher.publish(RelayStatusKind::Online, true, None).await;
                if rtt_measured_for.as_ref() != Some(&active.url) {
                    rtt_measured_for = Some(active.url.clone());
                    let rtt = measure_rtt(&active).await;
                    {
                        let mut current = write_relay(&relay);
                        if current.url == active.url {
                            current.rtt_ms = rtt;
                        }
                    }
                    publisher.publish(RelayStatusKind::Online, true, None).await;
                }
            }
            Err(message) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                clear_ticket(&latest_ticket).await;
                let status = if consecutive_failures == 1 {
                    RelayStatusKind::Degraded
                } else {
                    RelayStatusKind::Offline
                };
                publisher.publish(status, false, Some(message)).await;
            }
        }

        let sleep_for = if consecutive_failures == 0 {
            CHECK_INTERVAL
        } else {
            let current = retry_backoff;
            retry_backoff = retry_backoff
                .checked_mul(2)
                .unwrap_or(MAX_RETRY_BACKOFF)
                .min(MAX_RETRY_BACKOFF);
            // Jitter up to +25% so clients that lost the relay together (e.g.
            // a relay restart) don't all retry on the same deterministic ticks.
            let jitter_ms = if current.as_millis() > 0 {
                use rand::RngExt;
                rand::rng().random_range(0..=(current.as_millis() as u64 / 4))
            } else {
                0
            };
            current + std::time::Duration::from_millis(jitter_ms)
        };

        tokio::select! {
            _ = tokio::time::sleep(sleep_for) => {}
            // `retry_relay` / `switch_relay`: re-check now, skip the backoff.
            _ = retry_notify.notified() => {
                retry_backoff = INITIAL_RETRY_BACKOFF;
            }
            changed = relay_watch.updated() => {
                if changed.is_err() {
                    // Endpoint dropped; `closed()` below ends the loop.
                    endpoint.closed().await;
                }
                retry_backoff = INITIAL_RETRY_BACKOFF;
            }
            _ = endpoint.closed() => {
                clear_ticket(&latest_ticket).await;
                publisher
                    .publish(RelayStatusKind::Offline, false, Some("Endpoint closed".to_string()))
                    .await;
                break;
            }
        }
    }
}

/// Handshake time to the active relay, for the status UI. Accepts any
/// protocol version: this measures, it doesn't vet (`probe_relay` does).
async fn measure_rtt(active: &ActiveRelay) -> Option<u32> {
    let handshake = relay_handshake(&active.url, active.auth_token.as_deref(), ProtocolVersion::OLDEST, None);
    match tokio::time::timeout(ONLINE_TIMEOUT, handshake).await {
        Ok(Ok(rtt)) => Some(rtt),
        Ok(Err(e)) => {
            tracing::debug!("relay rtt probe failed: {e}");
            None
        }
        Err(_) => None,
    }
}

/// Online means homed on the *active* relay: right after a switch the
/// endpoint may still be advertising the previous one.
async fn check_relay(endpoint: &Endpoint, relay_url: &RelayUrl) -> Result<String, String> {
    let shown = display_url(relay_url);
    tokio::time::timeout(ONLINE_TIMEOUT, endpoint.online())
        .await
        .map_err(|_| format!("Timed out waiting for relay {shown}"))?;

    let addr = endpoint.addr();
    if !addr.addrs.iter().any(|t| matches!(t, TransportAddr::Relay(url) if url == relay_url)) {
        return Err(format!("Relay {shown} has not published a dialable address yet"));
    }

    Ok(EndpointTicket::new(addr).encode_string())
}

async fn refresh_ticket(
    latest_ticket: &Arc<Mutex<Option<String>>>,
    event_tx: &EventBus,
    ticket: String,
) {
    let mut current = latest_ticket.lock().await;
    if current.as_deref() == Some(ticket.as_str()) {
        return;
    }

    *current = Some(ticket.clone());
    drop(current);

    let _ = event_tx.send(Event::TicketRefreshed { ticket });
}

async fn clear_ticket(latest_ticket: &Arc<Mutex<Option<String>>>) {
    *latest_ticket.lock().await = None;
}

/// Emits `RelayStatusChanged` whenever the status, active relay or its RTT
/// changes.
struct StatusPublisher {
    node_id: String,
    relay: SharedRelay,
    relay_status: Arc<Mutex<RelayStatusKind>>,
    event_tx: EventBus,
    last: Option<(RelayStatusKind, RelayUrl, Option<u32>)>,
}

impl StatusPublisher {
    async fn publish(&mut self, status: RelayStatusKind, ticket_available: bool, message: Option<String>) {
        let active = read_relay(&self.relay);
        let key = (status.clone(), active.url.clone(), active.rtt_ms);
        if self.last.as_ref() == Some(&key) {
            return;
        }
        self.last = Some(key);
        *self.relay_status.lock().await = status.clone();
        tracing::info!(
            "Relay status: {status:?}{}",
            message.as_deref().map(|m| format!(" ({m})")).unwrap_or_default()
        );

        let _ = self.event_tx.send(Event::RelayStatusChanged {
            status,
            relay_url: display_url(&active.url),
            node_id: self.node_id.clone(),
            ticket_available,
            message,
            is_custom_relay: active.is_custom(),
            rtt_ms: active.rtt_ms,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node;
    use iroh::{EndpointAddr, SecretKey};

    fn public_key() -> iroh::PublicKey {
        SecretKey::generate().public()
    }

    #[test]
    fn ticket_unavailable_without_transport_addresses() {
        let addr = EndpointAddr::new(public_key());
        assert!(!ticket_available(&addr));
    }

    #[test]
    fn ticket_available_with_relay_address() {
        let relay_url = node::RELAY_URL.parse().unwrap();
        let addr = EndpointAddr::from_parts(public_key(), [TransportAddr::Relay(relay_url)]);
        assert!(ticket_available(&addr));
    }

    #[test]
    fn ticket_unavailable_with_only_local_ip_addresses() {
        let socket_addr = "127.0.0.1:12345".parse().unwrap();
        let lan_addr = "192.168.1.20:4433".parse().unwrap();
        let addr = EndpointAddr::from_parts(
            public_key(),
            [TransportAddr::Ip(socket_addr), TransportAddr::Ip(lan_addr)],
        );
        assert!(!ticket_available(&addr));
    }

    #[test]
    fn ticket_available_with_relay_and_ip_addresses() {
        let relay_url = node::RELAY_URL.parse().unwrap();
        let socket_addr = "127.0.0.1:12345".parse().unwrap();
        let addr = EndpointAddr::from_parts(
            public_key(),
            [TransportAddr::Ip(socket_addr), TransportAddr::Relay(relay_url)],
        );
        assert!(ticket_available(&addr));
    }

    #[tokio::test(start_paused = true)]
    async fn retry_notify_wakes_a_backoff_sleep_immediately() {
        // Mirrors the select! in monitor_relay: a pending notify_one permit
        // must cut a long backoff short.
        let notify = Arc::new(Notify::new());
        notify.notify_one();
        let woke_early = tokio::select! {
            _ = tokio::time::sleep(MAX_RETRY_BACKOFF) => false,
            _ = notify.notified() => true,
        };
        assert!(woke_early);
    }
}
