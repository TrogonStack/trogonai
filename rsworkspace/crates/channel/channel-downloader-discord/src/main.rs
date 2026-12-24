#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Discord media downloader (ADR#0044). It reads the gateway's raw Discord
//! stream on a durable of its own, beside the bridge's, and for every message
//! the bridge carries with files in a chat some principal owns, fetches each
//! file from Discord's CDN, stores it in `channel_media_objects_{prefix}` and
//! records the outcome in `channel_media_{prefix}`, keyed by the attachment's
//! id. The platform-neutral half is `channel-downloader`; which messages count
//! and which chat they belong to is `channel-discord`, shared with the bridge.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod constants;
mod fetch;
mod media;

use {
    anyhow::Context as _,
    channel_discord::{DiscordChannels, DiscordConfig, ThreadPlacement},
    channel_downloader::constants::REQUEST_TIMEOUT,
    channel_downloader::{MaxBytes, Platform, serve},
    constants::{DEFAULT_MAX_BYTES, INBOUND_DURABLE},
    fetch::DiscordFiles,
    media::DiscordMedia,
    tracing::{error, info},
    trogon_std::env::SystemEnv,
    trogon_std::fs::SystemFs,
    trogon_telemetry::ServiceName,
};

#[tokio::main]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> anyhow::Result<()> {
    // The Discord HTTP client builds its rustls config as it is created,
    // before the NATS connection would install a provider.
    trogon_std::install_default_crypto_provider();
    let config = DiscordConfig::from_env(&SystemEnv)?;
    let settings = &config.settings;
    let max_bytes = MaxBytes::from_env(&SystemEnv, DEFAULT_MAX_BYTES)?;
    trogon_telemetry::init_logger(ServiceName::ChannelDownloaderDiscord, [], &SystemEnv, &SystemFs);

    info!(max_bytes = max_bytes.get(), "Discord media downloader starting");
    // Which messages speak to the bot depends on who the bot is, asked of
    // Discord as the bridge asks it, so the two cannot disagree.
    let http = std::sync::Arc::new(twilight_http::Client::new(settings.bot_token.as_str().to_string()));
    let bot = channel_discord::identify_bot(&http)
        .await
        .context("could not identify the bot; is DISCORD_BOT_TOKEN valid?")?;
    let media = DiscordMedia {
        bot,
        placement: ThreadPlacement::new(DiscordChannels::new(http)),
    };
    let files = DiscordFiles::new(REQUEST_TIMEOUT).context("could not build the HTTP client")?;
    let result = serve(
        settings,
        Platform {
            durable: INBOUND_DURABLE,
            media: &media,
            files: &files,
            max_bytes,
            filter_subjects: std::slice::from_ref(&config.inbound_subject),
        },
    )
    .await;

    if let Err(e) = trogon_telemetry::shutdown_otel() {
        error!(error = %e, "OpenTelemetry shutdown failed");
    }
    result
}
