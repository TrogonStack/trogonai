#![cfg_attr(coverage_nightly, feature(coverage_attribute))]

//! Telegram channel bridge: the path from the gateway's raw Telegram stream to
//! an ACP agent. See `docs/architecture/multi-channel-agent-routing.md`.
//!
//! One worker, two halves: normalize (raw Update -> `InboundEvent`,
//! identity + conversation via KV, prompt via `AgentPort`) and render (agent
//! session notifications -> Telegram API calls). Everything channel-neutral
//! lives in `trogon-channel`; this binary is allowed to know about Telegram and
//! nothing else.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod constants;
mod outbound;
mod parse;

#[cfg(test)]
mod main_tests;
#[cfg(test)]
mod pipeline_tests;

use {
    agent_client_protocol::v1::schema::Implementation,
    channel_acp_port::{BridgeRuntime, BridgeSettings},
    channel_telegram::PLATFORM,
    constants::INBOUND_DURABLE,
    outbound::TelegramOutbound,
    parse::TelegramDecoder,
    teloxide::Bot,
    tracing::{error, info},
    trogon_std::env::SystemEnv,
    trogon_std::fs::SystemFs,
    trogon_telemetry::ServiceName,
};

#[tokio::main]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> anyhow::Result<()> {
    let settings = BridgeSettings::from_env(&SystemEnv, &PLATFORM)?;
    trogon_telemetry::init_logger(ServiceName::ChannelBridgeTelegram, [], &SystemEnv, &SystemFs);

    info!("Telegram channel bridge starting");

    let bot = Bot::new(settings.bot_token.as_str());
    let result = runtime(&settings, bot).serve().await.map_err(anyhow::Error::from);

    if let Err(e) = trogon_telemetry::shutdown_otel() {
        error!(error = %e, "OpenTelemetry shutdown failed");
    }
    result
}

/// Telegram's halves plugged into the shared runtime.
fn runtime(settings: &BridgeSettings, bot: Bot) -> BridgeRuntime<'_, TelegramDecoder<'_>, TelegramOutbound> {
    BridgeRuntime {
        settings,
        service: ServiceName::ChannelBridgeTelegram,
        client_info: Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        durable: INBOUND_DURABLE,
        filter_subjects: &[],
        acknowledge: None,
        inbound: TelegramDecoder {
            account: &settings.account,
            triggers: &settings.command_triggers,
        },
        outbound: TelegramOutbound::new(bot),
    }
}
