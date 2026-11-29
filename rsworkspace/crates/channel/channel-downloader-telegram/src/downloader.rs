#[cfg(test)]
mod tests;

use async_nats::jetstream::{AckKind, Message};
use teloxide::types::{Update, UpdateKind};
use tracing::{info, warn};
use trogon_channel::{ChannelAccount, ChannelStore, ChannelStoreError, MediaRecord, SafeToken};
use trogon_nats::jetstream::{ClaimResolveError, ClaimResolver, ObjectStoreGet, ObjectStorePut};

use crate::fetch::{FetchError, FetchFile};
use crate::media::media_of;

/// What became of one raw update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handled {
    /// Not a message with a file in it.
    NoMedia,
    /// A file in a chat no principal owns: dropped before the token is spent
    /// (ADR#0044: authorization precedes credential use).
    Unlinked,
    /// Its outcome is already recorded; a redelivery has nothing to do.
    AlreadyRecorded,
    /// Fetched and stored, or given up on; recorded either way.
    Recorded(MediaRecord),
    /// Not this time, but deliveries remain: left unacked for another try.
    Retry,
}

/// Why an update could not be settled. It is left unacked, so JetStream
/// delivers it again.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError<SE: std::error::Error + 'static, OE: std::error::Error + 'static> {
    #[error("failed to redeem the claim-checked update")]
    Claim(#[source] ClaimResolveError<SE>),
    #[error(transparent)]
    Store(#[from] ChannelStoreError),
    #[error("failed to store the downloaded file")]
    Object(#[source] OE),
    #[error("failed to acknowledge the update")]
    Ack(#[source] async_nats::Error),
}

/// The downloader: one raw Telegram update in, its file fetched and stored,
/// or its failure recorded, out.
pub struct Downloader<'a, F, O, S> {
    pub store: &'a ChannelStore,
    pub claims: &'a ClaimResolver<S>,
    pub objects: &'a O,
    pub files: &'a F,
    pub account: &'a ChannelAccount,
    /// The largest file fetched, in bytes.
    pub max_bytes: u64,
    /// The consumer's delivery limit: the delivery that reaches it is the last.
    pub limit: channel_acp_port::DeliveryLimit,
}

impl<F, O, S> Downloader<'_, F, O, S>
where
    F: FetchFile,
    O: ObjectStorePut,
    S: ObjectStoreGet,
{
    /// Settle one update. Every outcome is recorded before the update is
    /// acked, so giving up is written down rather than left as silence, and a
    /// record that cannot be written leaves the update for redelivery.
    pub async fn handle(&self, msg: &Message) -> Result<Handled, DownloadError<S::Error, O::Error>> {
        let body = self
            .claims
            .resolve(msg.headers.as_ref(), msg.payload.clone())
            .await
            .map_err(DownloadError::Claim)?;
        let delivered = msg.info().map_or(1, |info| info.delivered);
        let handled = self.settle(&body, delivered).await?;
        let reply = match handled {
            Handled::Retry => AckKind::Nak(None),
            _ => AckKind::Ack,
        };
        msg.ack_with(reply).await.map_err(DownloadError::Ack)?;
        Ok(handled)
    }

    async fn settle(&self, body: &[u8], delivered: i64) -> Result<Handled, DownloadError<S::Error, O::Error>> {
        let Ok(update) = serde_json::from_slice::<Update>(body) else {
            return Ok(Handled::NoMedia);
        };
        let UpdateKind::Message(message) = &update.kind else {
            return Ok(Handled::NoMedia);
        };
        let attachment = match media_of(message) {
            None => return Ok(Handled::NoMedia),
            Some(Ok(media)) => media,
            Some(Err(e)) => {
                warn!(error = %e, "A Telegram file could not be named; dropping");
                return Ok(Handled::NoMedia);
            }
        };
        let endpoint = self.account.endpoint_for(&SafeToken::from(message.chat.id.0));
        if self.store.principal_for(&endpoint).await?.is_none() {
            return Ok(Handled::Unlinked);
        }
        let handle = &attachment.platform_ref;
        if self.store.media_recorded(&endpoint, handle).await? {
            return Ok(Handled::AlreadyRecorded);
        }

        let key = handle.kv_key(&endpoint);
        let record = if attachment.size > self.max_bytes {
            // Telegram already says it is too big: not worth a `getFile`.
            failed(FetchError::<F::Error>::TooLarge {
                size: attachment.size,
                max: self.max_bytes,
            })
        } else {
            match self.files.fetch(handle, self.max_bytes).await {
                Ok(bytes) => {
                    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                    self.objects
                        .put(&key, &mut bytes.as_slice())
                        .await
                        .map_err(DownloadError::Object)?;
                    MediaRecord::Ready {
                        object_ref: key.clone(),
                        mime: attachment.mime.clone(),
                        size,
                    }
                }
                Err(e @ FetchError::Transient(_)) if !self.limit.is_last(delivered) => {
                    warn!(error = %e, delivered, "Fetching a Telegram file failed; trying again on redelivery");
                    return Ok(Handled::Retry);
                }
                Err(e @ FetchError::Transient(_)) => failed(format!("{e}, on the last of {delivered} tries")),
                Err(e) => failed(e),
            }
        };
        self.store.record_media(&endpoint, handle, &record).await?;
        info!(attachment = %key, outcome = ?record, "Recorded a Telegram file's outcome");
        Ok(Handled::Recorded(record))
    }
}

fn failed(error: impl std::fmt::Display) -> MediaRecord {
    MediaRecord::Failed {
        error: error.to_string(),
    }
}
