use serde::{Deserialize, Serialize};

/// How a command ended.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Exit {
    Status(u8),
    Signal(u8),
    TimedOut,
    /// A [`WorkerMessage::Kill`](crate::WorkerMessage::Kill) ended it.
    Interrupted,
}
