use futures::Stream;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;

use crate::models::{FileDiff, Message, Part, PermissionRequest, Session, SessionId};

const BUS_CAPACITY: usize = 1024;

// ---------------------------------------------------------------------------
// BusEvent
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BusEvent {
    SessionCreated { session: Session },
    SessionUpdated { session: Session },
    SessionDeleted { session_id: SessionId },
    SessionDiff { session_id: SessionId, diffs: Vec<FileDiff> },
    SessionError { session_id: SessionId, error: String },
    MessageCreated { message: Message },
    MessageUpdated { message: Message },
    PartCreated { part: Part },
    PartUpdated { part: Part },
    PermissionRequested { request: PermissionRequest },
    PermissionResponded { request_id: String, allow: bool },
    ServerConnected,
    GlobalDisposed,
    InstanceDisposed { directory: String },
    SkillsReloaded,
}

// ---------------------------------------------------------------------------
// Bus
// ---------------------------------------------------------------------------

pub struct Bus {
    sender: broadcast::Sender<BusEvent>,
}

impl Bus {
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(BUS_CAPACITY);
        Bus { sender }
    }

    /// Publish an event to all subscribers. Silently ignores send errors
    /// (no active receivers).
    pub fn publish(&self, event: BusEvent) {
        let _ = self.sender.send(event);
    }

    /// Subscribe to the bus. Returns a raw broadcast receiver.
    pub fn subscribe(&self) -> broadcast::Receiver<BusEvent> {
        self.sender.subscribe()
    }

    /// Subscribe to the bus as a `Stream`, skipping lagged messages.
    pub fn subscribe_stream(&self) -> impl Stream<Item = BusEvent> {
        BroadcastStream::new(self.sender.subscribe()).filter_map(|result| result.ok())
    }
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}
