#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Slack media downloader (ADR#0044). It reads the gateway's raw Slack stream
//! on a durable of its own, beside the bridge's, and for every message the
//! bridge carries with files in a chat some principal owns, fetches each file
//! from Slack with the bot token, stores it in `channel_media_objects_{prefix}`
//! and records the outcome in `channel_media_{prefix}`, keyed by the file's
//! id. The platform-neutral half is `channel-downloader`; which events count
//! and which chat they belong to is `channel-slack`, shared with the bridge.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod constants;
mod fetch;
mod media;

use {
    anyhow::Context as _,
    channel_downloader::constants::REQUEST_TIMEOUT,
    channel_downloader::{MaxBytes, Platform, serve},
    channel_slack::SlackConfig,
    constants::{DEFAULT_MAX_BYTES, INBOUND_DURABLE},
    fetch::SlackFiles,
    media::SlackMedia,
    tracing::{error, info},
    trogon_std::env::SystemEnv,
    trogon_std::fs::SystemFs,
    trogon_telemetry::ServiceName,
};

#[tokio::main]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> anyhow::Result<()> {
    // The HTTP clients build their rustls config as they are created, before
    // the NATS connection would install a provider.
    trogon_std::install_default_crypto_provider();
    let config = SlackConfig::from_env(&SystemEnv)?;
    let settings = &config.settings;
    let max_bytes = MaxBytes::from_env(&SystemEnv, DEFAULT_MAX_BYTES)?;
    trogon_telemetry::init_logger(ServiceName::ChannelDownloaderSlack, [], &SystemEnv, &SystemFs);

    info!(max_bytes = max_bytes.get(), "Slack media downloader starting");
    // Which events speak to the bot depends on who the bot is, asked of Slack
    // as the bridge asks it, so the two cannot disagree.
    let http = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .context("could not build the HTTP client")?;
    let bot = channel_slack::identify_bot(&http, &config.api_base, &settings.bot_token)
        .await
        .context("could not identify the bot; is SLACK_BOT_TOKEN a valid bot token?")?;
    let media = SlackMedia { bot };
    let files = SlackFiles::new(REQUEST_TIMEOUT, settings.bot_token.clone(), &config.files_base)
        .context("could not build the Slack file client")?;
    let events = config.events_subject();
    let result = serve(
        settings,
        Platform {
            durable: INBOUND_DURABLE,
            media: &media,
            files: &files,
            max_bytes,
            filter_subjects: std::slice::from_ref(&events),
        },
    )
    .await;

    if let Err(e) = trogon_telemetry::shutdown_otel() {
        error!(error = %e, "OpenTelemetry shutdown failed");
    }
    result
}
