#[cfg(test)]
mod tests;

use std::time::Duration;

use async_nats::jetstream::{AckKind, Message};
use channel_acp_port::{DeliveryLimit, GroupAdmission, interval_after, one_line};
use tokio::sync::Semaphore;
use tracing::{info, warn};
use trogon_channel::{
    Attachment, ChannelAccount, ChannelStore, ChannelStoreError, Endpoint, MediaKey, MediaRecord, MediaWrite,
};
use trogon_nats::jetstream::{ClaimResolveError, ClaimResolver, ObjectStoreGet, ObjectStorePut};

use crate::fetch::{FetchError, FetchFile};
use crate::media_message::{MediaMessage, ParseMedia};

/// What became of one raw message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handled {
    /// Not a message with a file in it.
    NoMedia,
    /// Files in a chat no principal owns: dropped before the token is spent
    /// (ADR#0044: authorization precedes credential use). A chat the bridge may
    /// yet open is retried first, and only dropped once deliveries run out.
    Unlinked,
    /// Every file's outcome is recorded, in the message's order.
    Settled(Vec<Settled>),
    /// The platform could not read the message even on its last delivery.
    /// Nothing is recorded: no file in it is known by name.
    Unreadable,
    /// Not this time, but deliveries remain: handed back for another try no
    /// sooner than this. Files already recorded are not fetched again.
    Retry { after: Duration },
}

/// What became of one file in a settled message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// Fetched and stored, or given up on; recorded either way.
    Recorded(MediaRecord),
    /// Its outcome was already recorded: a redelivery has nothing to do, and a
    /// failure has nothing to add.
    AlreadyRecorded,
}

/// What became of one file this time.
enum Attempt {
    Settled(Settled),
    Retry(Duration),
}

/// Why a message could not be settled. It is left unacked, so JetStream
/// delivers it again.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError<SE: std::error::Error + 'static> {
    #[error("failed to redeem the claim-checked message")]
    Claim(#[source] ClaimResolveError<SE>),
    #[error(transparent)]
    Store(#[from] ChannelStoreError),
    #[error("failed to acknowledge the message")]
    Ack(#[source] async_nats::Error),
}

type Failure<S> = DownloadError<<S as ObjectStoreGet>::Error>;

/// The downloader: one raw platform message in, each of its files fetched and
/// stored, or its failure recorded, out.
pub struct Downloader<'a, P, F, O, S> {
    pub store: &'a ChannelStore,
    pub claims: &'a ClaimResolver<S>,
    pub objects: &'a O,
    /// Reads a raw message's files.
    pub media: &'a P,
    /// Redeems a file's handle with the platform credential.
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
    /// How often an unsettled message is marked in progress, well inside the
    /// consumer's `ack_wait`.
    pub progress_every: Duration,
    /// One permit per message settled at once.
    pub slots: Semaphore,
}

impl<P, F, O, S> Downloader<'_, P, F, O, S>
where
    P: ParseMedia,
    F: FetchFile,
    O: ObjectStorePut,
    S: ObjectStoreGet,
{
    /// Settle one message. Every file's outcome is recorded before the message
    /// is acked, so giving up is written down rather than left as silence, and
    /// a record that cannot be written leaves the message for redelivery.
    ///
    /// The message is marked in progress until then, waiting for a slot
    /// included, so JetStream never redelivers one that is still being settled
    /// and no second attempt races the first.
    pub async fn handle(&self, msg: &Message) -> Result<Handled, Failure<S>> {
        let mut attempt = std::pin::pin!(self.attempt(msg));
        let mut progress = interval_after(self.progress_every);
        let handled = loop {
            tokio::select! {
                handled = &mut attempt => break handled?,
                _ = progress.tick() => {
                    if let Err(e) = msg.ack_with(AckKind::Progress).await {
                        warn!(error = %e, "Failed to mark a message in progress");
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

    async fn attempt(&self, msg: &Message) -> Result<Handled, Failure<S>> {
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

    async fn settle(&self, body: &[u8], delivered: i64) -> Result<Handled, Failure<S>> {
        let message = match self.media.media(body).await {
            Ok(Some(message)) => message,
            Ok(None) => return Ok(Handled::NoMedia),
            Err(e) if !self.limit.is_last(delivered) => {
                let after = backoff(self.retry_pause, delivered);
                warn!(error = %one_line(&e), delivered, ?after, "Reading a message's files failed; trying again");
                return Ok(Handled::Retry { after });
            }
            Err(e) => {
                warn!(error = %one_line(&e), delivered, "Reading a message's files failed on its last delivery; dropping");
                return Ok(Handled::Unreadable);
            }
        };
        if message.attachments.is_empty() {
            return Ok(Handled::NoMedia);
        }
        let endpoint = self.account.endpoint_for(&message.chat);
        if self.store.principal_for(&endpoint).await?.is_none() {
            // The bridge reads the same stream at its own pace, and the message
            // carrying these files may be the one that opens the chat.
            if self.may_be_opened(&message, &endpoint) && !self.limit.is_last(delivered) {
                return Ok(Handled::Retry {
                    after: backoff(self.retry_pause, delivered),
                });
            }
            return Ok(Handled::Unlinked);
        }

        // Every file is tried before a retry is asked for, so one that keeps
        // failing does not hold the others back; a redelivery finds those
        // recorded and fetches only what is left. It waits as long as the
        // longest wait any file was asked for.
        let mut settled = Vec::with_capacity(message.attachments.len());
        let mut retry: Option<Duration> = None;
        for attachment in &message.attachments {
            match self.settle_file(&endpoint, attachment, delivered).await? {
                Attempt::Settled(outcome) => settled.push(outcome),
                Attempt::Retry(after) => retry = retry.max(Some(after)),
            }
        }
        Ok(match retry {
            Some(after) => Handled::Retry { after },
            None => Handled::Settled(settled),
        })
    }

    async fn settle_file(
        &self,
        endpoint: &Endpoint,
        attachment: &Attachment,
        delivered: i64,
    ) -> Result<Attempt, Failure<S>> {
        let handle = &attachment.platform_ref;
        let key = MediaKey::of(endpoint, handle);
        if self.store.media_recorded(&key).await? {
            return Ok(Attempt::Settled(Settled::AlreadyRecorded));
        }

        let record = if let Some(size) = attachment.size.filter(|size| *size > self.max_bytes) {
            // The platform already says it is too big: not worth a fetch.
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
                    match self.objects.put(&object_ref, &mut bytes.as_slice()).await {
                        Ok(_) => MediaRecord::Ready {
                            object_ref,
                            mime: attachment.mime.clone(),
                            size,
                        },
                        // Like a failed fetch: the next file is still tried, and
                        // the message comes back for this one.
                        Err(e) if !self.limit.is_last(delivered) => {
                            let after = backoff(self.retry_pause, delivered);
                            warn!(error = %one_line(&e), delivered, ?after, "Storing a file failed; trying again");
                            return Ok(Attempt::Retry(after));
                        }
                        Err(e) => failed(format!(
                            "the file could not be stored: {}, on the last of {delivered} tries",
                            one_line(&e)
                        )),
                    }
                }
                Err(ref e @ FetchError::Transient { retry_after, .. }) if !self.limit.is_last(delivered) => {
                    let after = retry_after.unwrap_or_else(|| backoff(self.retry_pause, delivered));
                    warn!(error = %one_line(e), delivered, ?after, "Fetching a file failed; trying again");
                    return Ok(Attempt::Retry(after));
                }
                Err(e @ FetchError::Transient { .. }) => {
                    failed(format!("{}, on the last of {delivered} tries", one_line(&e)))
                }
                Err(e) => failed(one_line(&e)),
            }
        };
        Ok(Attempt::Settled(match self.store.record_media(&key, &record).await? {
            MediaWrite::Written => {
                info!(attachment = %key, outcome = ?record, "Recorded a file's outcome");
                Settled::Recorded(record)
            }
            MediaWrite::AlreadyRecorded => Settled::AlreadyRecorded,
        }))
    }

    /// Whether the bridge might still link an unlinked `chat`. Whether this
    /// sender is linked is not asked: someone else's message, ahead of this one
    /// in the bridge's lane for the chat, may open it too.
    fn may_be_opened(&self, message: &MediaMessage, chat: &Endpoint) -> bool {
        message.sender.as_ref().is_some_and(|sender| {
            let sender = self.account.endpoint_for(sender.token());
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
