#[cfg(test)]
mod tests;

use std::time::Duration;

use async_nats::jetstream::{AckKind, Message};
use channel_acp_port::{DeliveryLimit, GroupAdmission, interval_after, one_line};
use teloxide::types::{Message as TelegramMessage, Update, UpdateKind};
use tokio::sync::Semaphore;
use tracing::{info, warn};
use trogon_channel::{
    ChannelAccount, ChannelStore, ChannelStoreError, Endpoint, MediaKey, MediaRecord, MediaWrite, PlatformUserId,
    SafeToken,
};
use trogon_nats::jetstream::{ClaimResolveError, ClaimResolver, ObjectStoreGet, ObjectStorePut};

use crate::fetch::{FetchError, FetchFile};
use channel_telegram::media_of;

/// What became of one raw update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handled {
    /// Not a message with a file in it.
    NoMedia,
    /// A file in a chat no principal owns: dropped before the token is spent
    /// (ADR#0044: authorization precedes credential use). A chat the bridge may
    /// yet open is retried first, and only dropped once deliveries run out.
    Unlinked,
    /// Its outcome is already recorded: a redelivery has nothing to do, and a
    /// failure has nothing to add.
    AlreadyRecorded,
    /// Fetched and stored, or given up on; recorded either way.
    Recorded(MediaRecord),
    /// Not this time, but deliveries remain: handed back for another try no
    /// sooner than this.
    Retry { after: Duration },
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
    /// Who the bridge lets open a chat no principal owns: the downloader opens
    /// none, but waits for the bridge where it might.
    pub group_admission: GroupAdmission,
    /// The largest file fetched, in bytes.
    pub max_bytes: u64,
    /// The consumer's delivery limit: the delivery that reaches it is the last.
    pub limit: DeliveryLimit,
    /// How long the first retry waits, doubling with each delivery after it.
    pub retry_pause: Duration,
    /// How often an unsettled update is marked in progress, well inside the
    /// consumer's `ack_wait`.
    pub progress_every: Duration,
    /// One permit per update settled at once.
    pub slots: Semaphore,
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
    ///
    /// The update is marked in progress until then, waiting for a slot
    /// included, so JetStream never redelivers one that is still being settled
    /// and no second attempt races the first.
    pub async fn handle(&self, msg: &Message) -> Result<Handled, DownloadError<S::Error, O::Error>> {
        let mut attempt = std::pin::pin!(self.attempt(msg));
        let mut progress = interval_after(self.progress_every);
        let handled = loop {
            tokio::select! {
                handled = &mut attempt => break handled?,
                _ = progress.tick() => {
                    if let Err(e) = msg.ack_with(AckKind::Progress).await {
                        warn!(error = %e, "Failed to mark a Telegram update in progress");
                    }
                }
            }
        };
        let reply = match handled {
            Handled::Retry { after } => AckKind::Nak(Some(after)),
            _ => AckKind::Ack,
        };
        msg.ack_with(reply).await.map_err(DownloadError::Ack)?;
        Ok(handled)
    }

    async fn attempt(&self, msg: &Message) -> Result<Handled, DownloadError<S::Error, O::Error>> {
        // Only a closed semaphore refuses a permit, and nothing closes it.
        let _slot = self.slots.acquire().await;
        let body = self
            .claims
            .resolve(msg.headers.as_ref(), msg.payload.clone())
            .await
            .map_err(DownloadError::Claim)?;
        let delivered = msg.info().map_or(1, |info| info.delivered);
        self.settle(&body, delivered).await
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
            // The bridge reads the same stream at its own pace, and the message
            // carrying this file may be the one that opens the chat.
            if self.may_be_opened(message, &endpoint) && !self.limit.is_last(delivered) {
                return Ok(Handled::Retry {
                    after: backoff(self.retry_pause, delivered),
                });
            }
            return Ok(Handled::Unlinked);
        }
        let handle = &attachment.platform_ref;
        let key = MediaKey::of(&endpoint, handle);
        if self.store.media_recorded(&key).await? {
            return Ok(Handled::AlreadyRecorded);
        }

        let record = if let Some(size) = attachment.size.filter(|size| *size > self.max_bytes) {
            // Telegram already says it is too big: not worth a `getFile`.
            let too_large: FetchError<F::Error> = FetchError::TooLarge {
                size,
                max: self.max_bytes,
            };
            failed(one_line(&too_large))
        } else {
            match self.files.fetch(handle, self.max_bytes).await {
                Ok(bytes) => {
                    let object_ref = key.to_string();
                    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                    self.objects
                        .put(&object_ref, &mut bytes.as_slice())
                        .await
                        .map_err(DownloadError::Object)?;
                    MediaRecord::Ready {
                        object_ref,
                        mime: attachment.mime.clone(),
                        size,
                    }
                }
                Err(ref e @ FetchError::Transient { retry_after, .. }) if !self.limit.is_last(delivered) => {
                    let after = retry_after.unwrap_or_else(|| backoff(self.retry_pause, delivered));
                    warn!(error = %one_line(e), delivered, ?after, "Fetching a Telegram file failed; trying again");
                    return Ok(Handled::Retry { after });
                }
                Err(e @ FetchError::Transient { .. }) => {
                    failed(format!("{}, on the last of {delivered} tries", one_line(&e)))
                }
                Err(e) => failed(one_line(&e)),
            }
        };
        match self.store.record_media(&key, &record).await? {
            MediaWrite::Written => {
                info!(attachment = %key, outcome = ?record, "Recorded a Telegram file's outcome");
                Ok(Handled::Recorded(record))
            }
            MediaWrite::AlreadyRecorded => Ok(Handled::AlreadyRecorded),
        }
    }

    /// Whether the bridge might still link an unlinked `chat`. Whether this
    /// sender is linked is not asked: someone else's message, ahead of this one
    /// in the bridge's lane for the chat, may open it too.
    fn may_be_opened(&self, message: &TelegramMessage, chat: &Endpoint) -> bool {
        message.from.as_ref().is_some_and(|from| {
            let sender = self.account.endpoint_for(PlatformUserId::from(from.id.0).token());
            self.group_admission.may_open(chat, &sender)
        })
    }
}

fn failed(error: String) -> MediaRecord {
    MediaRecord::Failed { error }
}

/// `pause` before the second delivery, twice that before the third, and so on.
fn backoff(pause: Duration, delivered: i64) -> Duration {
    let doublings = u32::try_from(delivered.saturating_sub(1)).unwrap_or(0);
    pause.saturating_mul(2_u32.saturating_pow(doublings))
}
