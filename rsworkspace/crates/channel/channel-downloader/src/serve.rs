use channel_acp_port::{BridgeSettings, INBOUND_PROGRESS_INTERVAL, Inbound, open_inbound, seed_principals};
use futures::StreamExt as _;
use tokio::sync::Semaphore;
use tracing::warn;
use trogon_channel::{ChannelStore, ensure_media_objects};
use trogon_std::signal::shutdown_signal;

use crate::constants::{CONCURRENT_DOWNLOADS, RETRY_PAUSE};
use crate::downloader::Downloader;
use crate::fetch::FetchFile;
use crate::max_bytes::MaxBytes;
use crate::media_message::ParseMedia;

/// What a platform hands the shared downloader.
pub struct Platform<'a, P, F> {
    /// Its durable consumer on the raw stream, its own beside the bridge's so
    /// a slow download never holds a reply back (ADR#0044). A literal, like the
    /// bridge's: JetStream keys the ack floor by it.
    pub durable: &'static str,
    /// Reads its raw messages' files.
    pub media: &'a P,
    /// Redeems a file's handle with its credential.
    pub files: &'a F,
    pub max_bytes: MaxBytes,
    /// The raw stream's subjects to read, when it carries more than messages,
    /// as the bridge filters them. Empty reads the whole stream.
    pub filter_subjects: &'a [String],
}

/// Read the platform's raw stream until a shutdown signal, fetching each file
/// in a chat some principal owns into `channel_media_objects_{prefix}` and
/// recording its outcome in `channel_media_{prefix}`.
#[cfg_attr(coverage_nightly, coverage(off))]
pub async fn serve<P: ParseMedia, F: FetchFile>(
    settings: &BridgeSettings,
    platform: Platform<'_, P, F>,
) -> anyhow::Result<()> {
    let nats = acp_nats::nats::connect(settings.acp.nats(), settings.nats_connect_timeout).await?;
    let js = async_nats::jetstream::new(nats);
    let store = ChannelStore::ensure(&js, &settings.channel_prefix).await?;
    // The bridge seeds them too, but may not have yet, and a file in a chat no
    // principal owns is dropped for good.
    seed_principals(&store, settings).await?;
    let objects = ensure_media_objects(&js, &settings.channel_prefix).await?;
    let Inbound {
        claims,
        messages,
        limit,
    } = open_inbound(&js, settings, platform.durable, platform.filter_subjects).await?;
    let downloader = Downloader {
        store: &store,
        claims: &claims,
        objects: &objects,
        media: platform.media,
        files: platform.files,
        account: &settings.account,
        group_admission: settings.group_admission,
        max_bytes: platform.max_bytes.get(),
        limit,
        retry_pause: RETRY_PAUSE,
        progress_every: INBOUND_PROGRESS_INTERVAL,
        slots: Semaphore::new(CONCURRENT_DOWNLOADS),
    };

    // Each message is settled on its own and records under its own keys, so a
    // slow file need not hold the rest back. All are taken on as they arrive,
    // so one waiting for a slot is marked in progress too; the consumer's
    // `max_ack_pending` bounds them.
    let downloads = messages.for_each_concurrent(None, |msg| {
        let downloader = &downloader;
        async move {
            match msg {
                Err(e) => warn!(error = %e, "Reading the raw stream failed"),
                Ok(msg) => {
                    if let Err(e) = downloader.handle(&msg).await {
                        warn!(error = %e, "A message was left for redelivery");
                    }
                }
            }
        }
    });
    tokio::select! {
        () = shutdown_signal() => Ok(()),
        () = downloads => anyhow::bail!("the raw stream ended"),
    }
}
