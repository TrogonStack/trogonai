//! Decoder for dead letters written as JSON before they moved onto the decider
//! runtime. Those records carry no event type header; their delivery id is the
//! `Nats-Msg-Id` they were published with.

use serde::Deserialize;
use trogonai_proto::board::watchers::v1;

use super::{proto::dead_lettered, values::DeadLetter};

/// The JSON dead letter format, kept so stored records still replay.
#[derive(Debug, Deserialize)]
pub struct LegacyDeadLetter {
    board: String,
    watcher: String,
    cursor: String,
    attempts: u32,
}

impl LegacyDeadLetter {
    pub fn decode(payload: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(payload)
    }

    /// Converts the record into its event. `message_id` is the id it was published with.
    pub fn into_event(self, message_id: Option<&str>) -> v1::DeadLetterEvent {
        let delivery_id = message_id.map_or_else(
            || format!("{}.{}.{}", self.board, self.watcher, self.cursor),
            str::to_owned,
        );
        dead_lettered(&DeadLetter {
            delivery_id,
            board: self.board,
            watcher: self.watcher,
            cursor: self.cursor,
            attempts: self.attempts,
        })
    }
}
