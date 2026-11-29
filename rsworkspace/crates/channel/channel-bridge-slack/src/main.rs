#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Slack channel bridge: the path from the gateway's Slack stream to an ACP
//! agent and back. See `docs/architecture/multi-channel-agent-routing.md`.
//!
//! The same shape as the Telegram and Discord bridges: everything
//! channel-neutral lives in `trogon-channel` and `channel-acp-port`; this
//! binary decodes Slack events and talks to the Slack Web API, and knows
//! nothing else.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod config;
mod constants;
mod outbound;
mod pace;
mod parse;
mod slack_channel_id;
mod slack_ts;

use {
    agent_client_protocol::v1::schema::Implementation,
    anyhow::Context as _,
    channel_acp_port::BridgeRuntime,
    config::BridgeConfig,
    constants::{INBOUND_DURABLE, REQUEST_TIMEOUT},
    outbound::SlackOutbound,
    tracing::{error, info},
    trogon_std::env::SystemEnv,
    trogon_std::fs::SystemFs,
    trogon_telemetry::ServiceName,
};

#[tokio::main]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> anyhow::Result<()> {
    // The Slack HTTP client builds its rustls config as it is created, before
    // the NATS connection would install a provider.
    trogon_std::install_default_crypto_provider();
    let config = BridgeConfig::from_env(&SystemEnv)?;
    let settings = &config.settings;
    trogon_telemetry::init_logger(ServiceName::ChannelBridgeSlack, [], &SystemEnv, &SystemFs);

    info!("Slack channel bridge starting");

    let http = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .context("could not build the Slack HTTP client")?;
    let slack = SlackOutbound::new(http, settings.bot_token.clone(), config.api_base.clone());
    let bot = slack
        .bot_user()
        .await
        .context("could not identify the bot; is SLACK_BOT_TOKEN a valid bot token?")?;
    info!(bot = %bot, "Identified Slack bot");

    let result = BridgeRuntime {
        settings,
        service: ServiceName::ChannelBridgeSlack,
        client_info: Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        durable: INBOUND_DURABLE,
        filter_subjects: &config.inbound_filters,
        acknowledge: Some(&config.acknowledge),
        inbound: parse::SlackDecoder {
            bot,
            account: &settings.account,
            triggers: &settings.command_triggers,
            clock: trogon_std::SystemClock,
        },
        outbound: slack,
    }
    .serve()
    .await
    .map_err(anyhow::Error::from);

    if let Err(e) = trogon_telemetry::shutdown_otel() {
        error!(error = %e, "OpenTelemetry shutdown failed");
    }
    result
}
