use crate::{Event, StreamWritePrecondition};

/// A batch ready for conditional append. The runtime discards `pending` on
/// failure and passes it to [`ExecutionAdapter::committed`](super::ExecutionAdapter::committed) on success.
pub struct Prepared<Key, Pending> {
    /// Stream ID borrowed from a native command or returned by the guest.
    pub stream: Key,
    /// Guard resolved against the tail read while replaying this stream.
    pub precondition: StreamWritePrecondition,
    /// Encoded events to append atomically.
    pub events: Vec<Event>,
    /// Adapter state needed only after an acknowledged append.
    pub pending: Pending,
}
