mod constants;
#[cfg(test)]
mod tests;

use std::time::Duration;

use async_nats::jetstream;
use bytes::Bytes;
use futures::{Stream, TryStreamExt as _};
use tracing::warn;

use crate::media_key::MediaKey;
use crate::media_record::MediaOutcome;
use constants::REWATCH_PAUSE;

/// Why an attachment's outcome could not be read. Narrower than
/// [`crate::ChannelStoreError`], which the store builds on this module and so
/// is not this module's to name.
#[derive(Debug, thiserror::Error)]
pub enum MediaReadError {
    #[error("failed to open KV bucket {bucket}: {source}")]
    OpenBucket {
        bucket: String,
        #[source]
        source: jetstream::context::KeyValueError,
    },
    #[error("KV read failed: {0}")]
    Read(#[from] jetstream::kv::EntryError),
    #[error("stored record is not valid JSON: {0}")]
    Decode(#[from] serde_json::Error),
}

/// The readiness bucket of ADR#0044: one outcome per attachment.
pub(crate) fn media_bucket(prefix: &str) -> String {
    format!("channel_media_{prefix}")
}

/// Reads attachments' outcomes and nothing else: what a media tool needs, at
/// one bucket's cost, where [`crate::ChannelStore`] opens every registry. The
/// bucket is the store's to create; a reader only opens it.
#[derive(Clone)]
pub struct MediaReader {
    media: jetstream::kv::Store,
}

impl MediaReader {
    pub(crate) fn new(media: jetstream::kv::Store) -> Self {
        Self { media }
    }

    /// Open the readiness bucket a channel store created for `prefix`.
    pub async fn open(js: &jetstream::Context, prefix: &str) -> Result<Self, MediaReadError> {
        let bucket = media_bucket(prefix);
        match js.get_key_value(&bucket).await {
            Ok(media) => Ok(Self::new(media)),
            Err(source) => Err(MediaReadError::OpenBucket { bucket, source }),
        }
    }

    /// Wait up to `deadline` for an attachment's outcome. The watch starts from
    /// the key's current value, so an outcome recorded before the wait began is
    /// seen at once and one recorded during it as it lands; finding nothing is
    /// where waiting starts, not a failure. Nothing by the deadline is
    /// [`MediaOutcome::Unavailable`], which the deadline alone decides, so a
    /// downloader that never writes cannot keep a reader waiting, and a watch
    /// that breaks is replaced rather than taken for an absence.
    pub async fn await_media(&self, key: &MediaKey, deadline: Duration) -> Result<MediaOutcome, MediaReadError> {
        let key = key.to_string();
        // Most reads come after the download: one get answers them without a
        // watch. The watch replays history, so a record written in between, or
        // between one watch and the next, is still seen.
        let recorded = tokio::time::timeout(deadline, async {
            match self.media.get(&key).await? {
                Some(value) => Ok::<_, MediaReadError>(value),
                None => Ok(first_put(|| self.media.watch_with_history(&key)).await),
            }
        });
        match recorded.await {
            Ok(value) => Ok(MediaOutcome::Recorded(serde_json::from_slice(&value?)?)),
            Err(_) => Ok(MediaOutcome::Unavailable),
        }
    }
}

/// The first value any watch `open` opens delivers, opening another each time
/// one ends or fails. It never gives up: its caller's deadline does.
///
/// Generic over the future rather than taking an `AsyncFn`, so that a caller's
/// future stays `Send`.
async fn first_put<F, W>(open: impl Fn() -> F) -> Bytes
where
    F: Future<Output = Result<W, jetstream::kv::WatchError>>,
    W: Stream<Item = Result<jetstream::kv::Entry, jetstream::kv::WatcherError>> + Unpin,
{
    loop {
        match open().await {
            Ok(mut watch) => loop {
                match watch.try_next().await {
                    Ok(Some(entry)) if entry.operation == jetstream::kv::Operation::Put => return entry.value,
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(e) => {
                        warn!(error = %e, "A watch for an attachment's outcome failed; watching again");
                        break;
                    }
                }
            },
            Err(e) => warn!(error = %e, "Failed to watch for an attachment's outcome; trying again"),
        }
        tokio::time::sleep(REWATCH_PAUSE).await;
    }
}
