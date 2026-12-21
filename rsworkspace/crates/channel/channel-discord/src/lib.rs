#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! What the Discord bridge and the Discord media downloader both read from a
//! raw `MESSAGE_CREATE`, kept here so the two cannot disagree: which messages
//! speak to the bot, which chat a message belongs to, and its attachments. The
//! downloader checks a file's chat against the principals the bridge links, so
//! a chat named differently would be checked against the wrong principal.

mod attachments;
mod config;
pub mod constants;
mod http;
mod placement;
#[cfg(test)]
mod test_message;
mod thread_parent;

pub use attachments::{DiscordAttachment, attachments_of};
pub use config::DiscordConfig;
pub use http::{DiscordHttpError, identify_bot};
pub use placement::{Place, PlaceError, ThreadPlacement, addressed, place};
pub use thread_parent::{DiscordChannels, ThreadParent};
