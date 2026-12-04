#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Telegram media downloader (ADR#0044). It reads the gateway's raw Telegram
//! stream on a durable of its own, beside the bridge's, and for every message
//! carrying a file in a chat some principal owns, fetches the file with the bot
//! token, stores it in `channel_media_objects_{prefix}` and records the outcome
//! in `channel_media_{prefix}`, keyed by the attachment's handle. Readers wait
//! on that record; the bridge never waits for a download. The platform-neutral
//! half is `channel-downloader`; this crate reads Telegram updates and redeems
//! a `file_id`.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod constants;
mod fetch;
mod media;

use {
    channel_acp_port::{BridgeSettings, non_blank_var},
    channel_downloader::constants::{MAX_BYTES_VAR, REQUEST_TIMEOUT},
    channel_downloader::{MaxBytes, Platform, serve},
    channel_telegram::PLATFORM,
    constants::{BOT_API_MAX_BYTES, INBOUND_DURABLE},
    fetch::{TelegramFiles, bot},
    media::TelegramMedia,
    tracing::{error, info},
    trogon_std::env::SystemEnv,
    trogon_std::fs::SystemFs,
    trogon_telemetry::ServiceName,
};

#[tokio::main]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> anyhow::Result<()> {
    let settings = BridgeSettings::from_env(&SystemEnv, &PLATFORM)?;
    let max_bytes = match non_blank_var(&SystemEnv, MAX_BYTES_VAR) {
        Some(raw) => raw
            .parse::<MaxBytes>()
            .map_err(|e| anyhow::anyhow!("{MAX_BYTES_VAR} must be a positive number of bytes: {e}"))?,
        None => BOT_API_MAX_BYTES,
    };
    trogon_telemetry::init_logger(ServiceName::ChannelDownloaderTelegram, [], &SystemEnv, &SystemFs);

    info!(max_bytes = max_bytes.get(), "Telegram media downloader starting");
    let files = TelegramFiles::new(bot(settings.bot_token.as_str(), REQUEST_TIMEOUT)?);
    let result = serve(
        &settings,
        Platform {
            durable: INBOUND_DURABLE,
            media: &TelegramMedia,
            files: &files,
            max_bytes,
        },
    )
    .await;

    if let Err(e) = trogon_telemetry::shutdown_otel() {
        error!(error = %e, "OpenTelemetry shutdown failed");
    }
    result
}
