#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Discord channel bridge: the path from the gateway's raw Discord stream to
//! an ACP agent and back. See `docs/architecture/multi-channel-agent-routing.md`.
//!
//! The same two halves as the Telegram bridge: normalize (raw `MESSAGE_CREATE`
//! -> `InboundEvent`, identity + conversation via KV, prompt via `AgentPort`)
//! and render (agent session notifications -> Discord API calls). Everything
//! channel-neutral lives in `trogon-channel` and `channel-acp-port`; this
//! binary is allowed to know about Discord and nothing else.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod config;
mod constants;
mod outbound;
mod parse;
mod thread_parent;

use {
    agent_client_protocol::v1::schema::Implementation,
    anyhow::Context as _,
    channel_acp_port::BridgeRuntime,
    config::BridgeConfig,
    constants::INBOUND_DURABLE,
    outbound::DiscordOutbound,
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
    let config = BridgeConfig::from_env(&SystemEnv)?;
    let settings = &config.settings;
    trogon_telemetry::init_logger(ServiceName::ChannelBridgeDiscord, [], &SystemEnv, &SystemFs);

    info!("Discord channel bridge starting");

    // Who this bot is decides what counts as being spoken to (a mention) and
    // which messages are its own. Asking Discord at boot, rather than taking
    // it as configuration, means the two can never disagree with the token.
    let http = std::sync::Arc::new(twilight_http::Client::new(settings.bot_token.as_str().to_string()));
    let bot = http
        .current_user()
        .await
        .context("could not identify the bot; is DISCORD_BOT_TOKEN valid?")?
        .model()
        .await
        .context("could not read the bot's own user")?
        .id;
    info!(bot = %bot, "Identified Discord bot");

    let result = BridgeRuntime {
        settings,
        service: ServiceName::ChannelBridgeDiscord,
        client_info: Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        durable: INBOUND_DURABLE,
        filter_subjects: std::slice::from_ref(&config.inbound_subject),
        acknowledge: None,
        inbound: parse::DiscordDecoder {
            bot,
            account: &settings.account,
            triggers: &settings.command_triggers,
            channels: thread_parent::DiscordChannels::new(http.clone()),
            parents: std::cell::RefCell::default(),
        },
        outbound: DiscordOutbound::new(http),
    }
    .serve()
    .await
    .map_err(anyhow::Error::from);

    if let Err(e) = trogon_telemetry::shutdown_otel() {
        error!(error = %e, "OpenTelemetry shutdown failed");
    }
    result
}
