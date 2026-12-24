use crate::models::{SwarmEvent, SwarmEventKind};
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
        if !matches!(event.kind, SwarmEventKind::AgentChunk)
            && let Err(err) = self.store.insert_event(&event) {
                warn!("failed persisting swarm event {}: {err}", event.id);
            }
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SwarmEvent> {
        self.tx.subscribe()
    }
}
