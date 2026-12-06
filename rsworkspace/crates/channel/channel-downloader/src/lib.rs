#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! The platform-neutral half of a channel media downloader (ADR#0044).
//!
//! A downloader reads its platform's raw stream on a durable of its own,
//! beside the bridge's, and for every message carrying files in a chat some
//! principal owns, fetches each file with the platform credential, stores it
//! in `channel_media_objects_{prefix}` and records the outcome in
//! `channel_media_{prefix}`, keyed by the attachment's handle. Readers wait on
//! that record; the bridge never waits for a download.
//!
//! A platform supplies two things: [`ParseMedia`], which reads its raw
//! messages, and [`FetchFile`], which redeems a handle. Everything else, the
//! principal check, the wait for the bridge to open a chat, the size limit,
//! retries and the record, is here.

pub mod constants;
mod downloader;
mod fetch;
mod max_bytes;
mod media_message;
mod serve;

pub use downloader::{DownloadError, Downloader, Handled, Settled};
pub use fetch::{FetchError, FetchFile, collect, retry_after};
pub use max_bytes::MaxBytes;
pub use media_message::{MediaFile, MediaMessage, ParseMedia};
pub use serve::{Platform, serve};
