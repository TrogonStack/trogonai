//! Event codec traits for domain event serialization.
//!
//! These traits define the bytes boundary between domain events and storage
//! adapters. They come from `trogon-decider-codec`, which guest WASM modules can
//! depend on without pulling tokio, uuid, or chrono.

pub use trogon_decider_codec::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventPayloadError, EventType};
