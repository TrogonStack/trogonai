#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Telegram media downloader (ADR#0044). It reads the gateway's raw Telegram
//! stream on a durable of its own, beside the bridge's, and for every message
//! carrying a file in a chat some principal owns, fetches the file with the bot
//! token, stores it in `channel_media_objects_{prefix}` and records the outcome
//! in `channel_media_{prefix}`, keyed by the attachment's handle. Readers wait
//! on that record; the bridge never waits for a download.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod constants;
mod downloader;
mod fetch;
mod max_bytes;

use {
    channel_acp_port::{
        BridgeSettings, INBOUND_PROGRESS_INTERVAL, Inbound, non_blank_var, open_inbound, seed_principals,
    },
    channel_telegram::PLATFORM,
    constants::{CONCURRENT_DOWNLOADS, INBOUND_DURABLE, MAX_BYTES_VAR, REQUEST_TIMEOUT, RETRY_PAUSE},
    downloader::Downloader,
    fetch::{TelegramFiles, bot},
    futures::StreamExt as _,
    max_bytes::MaxBytes,
    tokio::sync::Semaphore,
    tracing::{error, info, warn},
    trogon_channel::{ChannelStore, ensure_media_objects},
    trogon_std::env::SystemEnv,
    trogon_std::fs::SystemFs,
    trogon_std::signal::shutdown_signal,
    trogon_telemetry::ServiceName,
};

#[tokio::main]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> anyhow::Result<()> {
    let settings = BridgeSettings::from_env(&SystemEnv, &PLATFORM)?;
    let max_bytes = match non_blank_var(&SystemEnv, MAX_BYTES_VAR) {
        Some(raw) => raw
            .parse()
            .map_err(|e| anyhow::anyhow!("{MAX_BYTES_VAR} must be a positive number of bytes: {e}"))?,
        None => MaxBytes::default(),
    };
    trogon_telemetry::init_logger(ServiceName::ChannelDownloaderTelegram, [], &SystemEnv, &SystemFs);

    info!(max_bytes = max_bytes.get(), "Telegram media downloader starting");
    let result = serve(&settings, max_bytes).await;

    if let Err(e) = trogon_telemetry::shutdown_otel() {
        error!(error = %e, "OpenTelemetry shutdown failed");
    }
    result
}

#[cfg_attr(coverage_nightly, coverage(off))]
async fn serve(settings: &BridgeSettings, max_bytes: MaxBytes) -> anyhow::Result<()> {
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
    } = open_inbound(&js, settings, INBOUND_DURABLE, &[]).await?;
    let downloader = Downloader {
        store: &store,
        claims: &claims,
        objects: &objects,
        files: &TelegramFiles::new(bot(settings.bot_token.as_str(), REQUEST_TIMEOUT)?),
        account: &settings.account,
        group_admission: settings.group_admission,
        max_bytes: max_bytes.get(),
        limit,
        retry_pause: RETRY_PAUSE,
        progress_every: INBOUND_PROGRESS_INTERVAL,
        slots: Semaphore::new(CONCURRENT_DOWNLOADS),
    };

    // Each update is settled on its own and records under its own key, so a
    // slow file need not hold the rest back. All are taken on as they arrive,
    // so one waiting for a slot is marked in progress too; the consumer's
    // `max_ack_pending` bounds them.
    let downloads = messages.for_each_concurrent(None, |msg| {
        let downloader = &downloader;
        async move {
            match msg {
                Err(e) => warn!(error = %e, "Reading the raw Telegram stream failed"),
                Ok(msg) => {
                    if let Err(e) = downloader.handle(&msg).await {
                        warn!(error = %e, "A Telegram update was left for redelivery");
                    }
                }
            }
        }
    });
    tokio::select! {
        () = shutdown_signal() => Ok(()),
        () = downloads => anyhow::bail!("the raw Telegram stream ended"),
    }
}
