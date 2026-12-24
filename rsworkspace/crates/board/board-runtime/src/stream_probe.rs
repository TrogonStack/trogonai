//! Finds out whether a stream holds anything new without creating a consumer.
//!
//! An ordered consumer has a random name and lives until its inactivity threshold passes. A loop
//! that opens one per tick leaves a trail of them on the server and in anything that labels
//! metrics by consumer name, whether or not there was anything to read.

use anyhow::Result;
use async_nats::jetstream::stream::{RawMessageErrorKind, Stream};
use futures_util::future::try_join_all;

/// The sequence of the first message at or after `from` on `filter`. The stream leader answers, so
/// a message whose publish was acknowledged is never missed.
pub(crate) async fn next_sequence(stream: &Stream, filter: &str, from: u64) -> Result<Option<u64>> {
    match stream.get_first_raw_message_by_subject(filter, from).await {
        Ok(message) => Ok(Some(message.sequence)),
        Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Whether any of `filters` matches a message at or after `from`.
pub(crate) async fn has_next(stream: &Stream, filters: &[String], from: u64) -> Result<bool> {
    let found = try_join_all(filters.iter().map(|filter| next_sequence(stream, filter, from))).await?;
    Ok(found.iter().any(Option::is_some))
}

#[cfg(test)]
mod tests;
