use std::future::Future;

use super::{AppendFailure, StreamPosition};
use crate::Event;

/// The physical store head used by an atomic multi-stream append.
///
/// Zero means the store has no events. Stores with a non-zero base sequence can
/// still use this as an opaque token returned by [`StoreHeadRead`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StoreHead(u64);

impl StoreHead {
    /// Creates a store head from its backend representation.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the backend representation.
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for StoreHead {
    fn from(value: u64) -> Self {
        Self::new(value)
    }
}

impl From<Option<StreamPosition>> for StoreHead {
    fn from(position: Option<StreamPosition>) -> Self {
        position.map_or(Self(0), |position| Self(position.as_u64()))
    }
}

/// Optimistic concurrency condition for an atomic multi-stream append.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreWritePrecondition {
    /// Append without checking the physical store head.
    Any,
    /// Append only if the physical store is still at the observed head.
    At(StoreHead),
}

/// One stream's contribution to an atomic append.
#[derive(Debug, Clone, PartialEq)]
pub struct AtomicStreamAppend<'a, StreamId: ?Sized> {
    /// Stream receiving these events.
    pub stream_id: &'a StreamId,
    /// Events appended to the stream in order.
    pub events: Vec<Event>,
}

/// Request to append events to several streams atomically.
#[derive(Debug, Clone, PartialEq)]
pub struct AppendAtomicRequest<'a, StreamId: ?Sized> {
    /// Condition on the physical store head.
    pub store_write_precondition: StoreWritePrecondition,
    /// Per-stream event batches.
    pub appends: Vec<AtomicStreamAppend<'a, StreamId>>,
}

/// Result of a successful atomic append.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendAtomicResponse {
    /// Physical store head after the atomic append.
    pub store_position: StreamPosition,
}

/// Appends events to several streams as one backend transaction.
pub trait StreamAppendAtomic<StreamId: ?Sized>: Send + Sync {
    /// Backend-specific append error.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Appends every stream's events atomically.
    fn append_atomic(
        &self,
        request: AppendAtomicRequest<'_, StreamId>,
    ) -> impl Future<Output = Result<AppendAtomicResponse, Self::Error>> + Send;

    /// Says whether `error` was the physical store moving under the append.
    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        let _ = error;
        AppendFailure::Fatal
    }
}

/// Reads the physical store head used by atomic appends.
pub trait StoreHeadRead {
    /// Backend-specific read error.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Reads the current physical store head.
    fn read_store_head(&self) -> impl Future<Output = Result<StoreHead, Self::Error>> + Send;
}
