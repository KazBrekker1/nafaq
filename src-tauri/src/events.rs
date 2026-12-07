//! Event fan-out: one emit point, two consumers.
//!
//! - The **UI** broadcast channel feeds the frontend forwarder. It is lossy by
//!   design (a slow webview just lags), so nothing the backend itself depends
//!   on may ride only on it.
//! - The **internal** unbounded mpsc channel carries the events backend logic
//!   reacts to (disconnect cleanup, control dispatch, ticket re-announce,
//!   outbox flush, keyframe notifications). It never drops, so a burst of UI
//!   traffic can't make the backend miss a `PeerDisconnected`.

use tokio::sync::{broadcast, mpsc};

use crate::messages::Event;

/// Capacity of the frontend broadcast channel.
pub const UI_EVENT_CAPACITY: usize = 1024;

#[derive(Clone, Debug)]
pub struct EventBus {
    ui: broadcast::Sender<Event>,
    internal: Option<mpsc::UnboundedSender<Event>>,
}

impl EventBus {
    /// A bus with an internal channel, sharing an existing UI broadcast.
    pub fn with_ui(ui: broadcast::Sender<Event>) -> (Self, mpsc::UnboundedReceiver<Event>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                ui,
                internal: Some(tx),
            },
            rx,
        )
    }

    /// Emits `event` to the frontend and, if backend logic reacts to it, to
    /// the internal channel too.
    pub fn send(&self, event: Event) {
        if let Some(internal) = &self.internal {
            if is_internal(&event) {
                let _ = internal.send(event.clone());
            }
        }
        let _ = self.ui.send(event);
    }

}

/// Events the backend's internal dispatcher acts on.
pub fn is_internal(event: &Event) -> bool {
    matches!(
        event,
        Event::PeerConnected { .. }
            | Event::PeerDisconnected { .. }
            | Event::ControlReceived { .. }
            | Event::TicketRefreshed { .. }
            | Event::DmConnected { .. }
            | Event::PresenceChanged { online: true, .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn internal_events_reach_both_channels_and_ui_events_only_the_ui() {
        let (ui, mut ui_rx) = broadcast::channel(8);
        let (bus, mut internal_rx) = EventBus::with_ui(ui);
        bus.send(Event::PeerDisconnected {
            peer_id: "a".into(),
        });
        bus.send(Event::ChatReceived {
            peer_id: "a".into(),
            message: "hi".into(),
        });
        assert!(matches!(
            internal_rx.try_recv().unwrap(),
            Event::PeerDisconnected { .. }
        ));
        assert!(internal_rx.try_recv().is_err(), "chat is UI-only");
        assert!(matches!(
            ui_rx.recv().await.unwrap(),
            Event::PeerDisconnected { .. }
        ));
        assert!(matches!(
            ui_rx.recv().await.unwrap(),
            Event::ChatReceived { .. }
        ));
    }

    #[test]
    fn internal_channel_never_drops_under_ui_lag() {
        let (ui, _ui_rx) = broadcast::channel(2);
        let (bus, mut internal_rx) = EventBus::with_ui(ui);
        for n in 0..100 {
            bus.send(Event::PeerDisconnected {
                peer_id: n.to_string(),
            });
        }
        let mut count = 0;
        while internal_rx.try_recv().is_ok() {
            count += 1;
        }
        assert_eq!(count, 100);
    }
}
