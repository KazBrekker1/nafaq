use std::sync::Arc;
use std::time::Duration;

use iroh::{Endpoint, EndpointAddr, TransportAddr, Watcher};
use iroh_tickets::endpoint::EndpointTicket;
use iroh_tickets::Ticket;
use tokio::sync::{Mutex, Notify};

use crate::events::EventBus;
use crate::messages::{Event, RelayStatusKind};
use crate::node;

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
    latest_ticket: Arc<Mutex<Option<String>>>,
    relay_status: Arc<Mutex<RelayStatusKind>>,
    event_tx: EventBus,
    retry_notify: Arc<Notify>,
) {
    let node_id = endpoint.id().to_string();
    let mut consecutive_failures = 0_u32;
    let mut retry_backoff = INITIAL_RETRY_BACKOFF;
    // Re-check as soon as the home relay connects or drops instead of waiting
    // out the poll/backoff timer: a slow first connect used to leave the app
    // "not ready" (no ticket, calls blocked) for up to a minute after the
    // relay was actually up.
    let mut relay_watch = endpoint.home_relay_status();

    publish_status(
        &relay_status,
        &event_tx,
        &node_id,
        RelayStatusKind::Connecting,
        false,
        Some(format!("Connecting to relay {}", node::RELAY_URL)),
    )
    .await;

    loop {
        match check_relay(&endpoint).await {
            Ok(ticket) => {
                consecutive_failures = 0;
                retry_backoff = INITIAL_RETRY_BACKOFF;
                refresh_ticket(&latest_ticket, &event_tx, ticket).await;
                publish_status(
                    &relay_status,
                    &event_tx,
                    &node_id,
                    RelayStatusKind::Online,
                    true,
                    None,
                )
                .await;
            }
            Err(message) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                clear_ticket(&latest_ticket).await;
                let status = if consecutive_failures == 1 {
                    RelayStatusKind::Degraded
                } else {
                    RelayStatusKind::Offline
                };
                publish_status(
                    &relay_status,
                    &event_tx,
                    &node_id,
                    status,
                    false,
                    Some(message),
                )
                .await;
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
            // `retry_relay`: the user asked to retry now, so skip the backoff.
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
                publish_status(
                    &relay_status,
                    &event_tx,
                    &node_id,
                    RelayStatusKind::Offline,
                    false,
                    Some("Endpoint closed".to_string()),
                )
                .await;
                break;
            }
        }
    }
}

async fn check_relay(endpoint: &Endpoint) -> Result<String, String> {
    tokio::time::timeout(ONLINE_TIMEOUT, endpoint.online())
        .await
        .map_err(|_| format!("Timed out waiting for relay {}", node::RELAY_URL))?;

    let addr = endpoint.addr();
    if !ticket_available(&addr) {
        return Err(format!(
            "Relay {} has not published a dialable address yet",
            node::RELAY_URL
        ));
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

async fn publish_status(
    relay_status: &Arc<Mutex<RelayStatusKind>>,
    event_tx: &EventBus,
    node_id: &str,
    status: RelayStatusKind,
    ticket_available: bool,
    message: Option<String>,
) {
    let mut current = relay_status.lock().await;
    if *current == status {
        return;
    }

    *current = status.clone();
    drop(current);
    tracing::info!("Relay status: {status:?}{}", message.as_deref().map(|m| format!(" ({m})")).unwrap_or_default());

    let _ = event_tx.send(Event::RelayStatusChanged {
        status,
        relay_url: node::RELAY_URL.to_string(),
        node_id: node_id.to_string(),
        ticket_available,
        message,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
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
