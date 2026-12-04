//! What every Telegram process agrees on: which platform it is, and how a
//! message names the file it carries. The bridge announces that file as an
//! attachment and the downloader fetches it, so both read it the same way or
//! the handle one announces is not the one the other records.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod constants;
mod media;

pub use constants::PLATFORM;
pub use media::{MediaError, media_of, reported_size};
