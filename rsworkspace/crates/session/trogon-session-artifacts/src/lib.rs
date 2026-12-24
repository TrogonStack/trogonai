//! The pure core of the session artifact read contract in `docs/architecture/session-artifacts.md`.
//!
//! - [`ChunkManifest`] hashes an artifact in fixed-size chunks when it is recorded, and carries
//!   the manifest a store serves and a caller checks.
//! - [`RangePlan`] decides which bytes a range read serves and what the caller can check about them.
//! - [`read_range`] reads a planned range from an artifact object.
//! - [`TrustedManifest`] is a served manifest the caller has checked against the event log, and
//!   [`check_range`] checks a served range against it.
//!
//! Availability, authorization and the transport binding are not here.
mod chunk_manifest;
mod chunk_size;
mod constants;
mod range_cap;
mod range_check;
mod range_error;
mod range_plan;
mod range_read;
mod range_request;
mod trusted_manifest;
mod verification;

pub use chunk_manifest::{ChunkManifest, ChunkManifestError};
pub use chunk_size::{ChunkSize, ChunkSizeError};
pub use range_cap::{RangeCap, RangeCapError};
pub use range_check::{RangeCheckError, check_range};
pub use range_error::RangeError;
pub use range_plan::RangePlan;
pub use range_read::{RangeReadError, read_range};
pub use range_request::RangeRequest;
pub use trusted_manifest::{TrustedManifest, TrustedManifestError};
pub use verification::Verification;
