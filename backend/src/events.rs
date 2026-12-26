use crate::models::SwarmEvent;
use crate::store::Store;
use tokio::sync::broadcast;
use tracing::warn;

/// Broadcast real-time event hub with durable SQLite audit logging.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<SwarmEvent>,
    store: Store,
}

impl EventBus {
    pub fn new(store: Store) -> Self {
        let (tx, _) = broadcast::channel(4096);
        Self { tx, store }
    }

    /// Publish an event to live subscribers and persist durable milestones to SQLite.
    pub fn emit(&self, event: SwarmEvent) {
        if event.kind.is_live_only() {
            if self.tx.receiver_count() > 0 {
                let _ = self.tx.send(event);
            }
            return;
        }
        // Persist/buffer before notifying live subscribers so any immediate `list_events`
        // triggered by a subscriber always sees this event.
        if self.tx.receiver_count() > 0 {
            if let Err(err) = self.store.queue_event(event.clone()) {
                warn!("failed persisting swarm event {}: {err}", event.id);
            }
            let _ = self.tx.send(event);
        } else if let Err(err) = self.store.queue_event(event) {
            warn!("failed persisting swarm event: {err}");
        }
    }

    /// Publish an event that has already been persisted to SQLite in a combined transaction.
    pub fn emit_live_only(&self, event: SwarmEvent) {
        if self.tx.receiver_count() > 0 {
            let _ = self.tx.send(event);
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SwarmEvent> {
        self.tx.subscribe()
    }

    pub fn has_subscribers(&self) -> bool {
        self.tx.receiver_count() > 0
    }
}
