#[cfg(test)]
pub(crate) mod tests;

use std::time::Duration;

use tokio::io::AsyncReadExt as _;
use trogon_channel::{
    ChannelAccount, MediaKey, MediaKeyError, MediaOutcome, MediaReadError, MediaReader, MediaRecord, MimeType,
};
use trogon_nats::jetstream::ObjectStoreGet;

/// What opening one attachment came to, as the agent is to be told it.
#[derive(Debug)]
pub enum Opened {
    File {
        key: MediaKey,
        mime: MimeType,
        bytes: Vec<u8>,
    },
    /// Stored, but more than the `max` bytes the agent is handed inline.
    TooLarge {
        max: u64,
    },
    /// The downloader gave up, and why.
    Failed {
        error: String,
    },
    /// Nothing recorded by the deadline: the downloader is behind or down.
    Unavailable,
    NotAKey(MediaKeyError),
    /// A key on another bot account. That account's files are not this
    /// session's to open, however the key was learned.
    OtherAccount,
}

/// Why an attachment could not be opened for a reason that is the system's,
/// not the file's.
#[derive(Debug, thiserror::Error)]
pub enum OpenError<E: std::error::Error + 'static> {
    #[error(transparent)]
    Outcome(#[from] MediaReadError),
    #[error("the stored file could not be fetched")]
    Object(#[source] E),
    #[error("the stored file could not be read")]
    Read(#[source] std::io::Error),
}

/// The reader of ADR#0044 §5: waits for an attachment's outcome, at the moment
/// the agent asks for the file, and fetches the bytes when there are any.
pub struct Opener<S> {
    pub media: MediaReader,
    pub objects: S,
    /// The only account whose files this session may open.
    pub account: ChannelAccount,
    pub wait: Duration,
    pub max_inline_bytes: u64,
}

impl<S: ObjectStoreGet> Opener<S> {
    pub async fn open(&self, raw_key: &str) -> Result<Opened, OpenError<S::Error>> {
        let key = match MediaKey::parse(raw_key.trim()) {
            Ok(key) => key,
            Err(e) => return Ok(Opened::NotAKey(e)),
        };
        if key.account() != &self.account {
            return Ok(Opened::OtherAccount);
        }
        let (object_ref, mime, size) = match self.media.await_media(&key, self.wait).await? {
            MediaOutcome::Unavailable => return Ok(Opened::Unavailable),
            MediaOutcome::Recorded(MediaRecord::Failed { error }) => return Ok(Opened::Failed { error }),
            MediaOutcome::Recorded(MediaRecord::Ready { object_ref, mime, size }) => (object_ref, mime, size),
        };
        let max = self.max_inline_bytes;
        if size > max {
            return Ok(Opened::TooLarge { max });
        }
        let reader = self.objects.get(&object_ref).await.map_err(OpenError::Object)?;
        // Read one byte past the limit, so a stored file larger than its record
        // says is still refused without being read whole.
        let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
        reader
            .take(max.saturating_add(1))
            .read_to_end(&mut bytes)
            .await
            .map_err(OpenError::Read)?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max {
            return Ok(Opened::TooLarge { max });
        }
        Ok(Opened::File { key, mime, bytes })
    }
}
