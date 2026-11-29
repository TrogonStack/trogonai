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

use {
    agent_client_protocol::v1::schema::Implementation,
    anyhow::Context as _,
    channel_acp_port::{BridgeRuntime, InboundSource, open_inbound},
    config::BridgeConfig,
    outbound::DiscordOutbound,
    tracing::{error, info},
    trogon_channel::store::PrincipalRecord,
    trogon_channel::{ChannelStore, PrincipalId, SafeToken},
    trogon_std::env::SystemEnv,
    trogon_std::fs::SystemFs,
    trogon_std::signal::shutdown_signal,
    trogon_telemetry::ServiceName,
};

#[tokio::main]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> anyhow::Result<()> {
    // The Discord HTTP client builds its rustls config as it is created,
    // before the NATS connection would install a provider.
    trogon_std::install_default_crypto_provider();
    let config = BridgeConfig::from_env(&SystemEnv)?;
    trogon_telemetry::init_logger(ServiceName::ChannelBridgeDiscord, [], &SystemEnv, &SystemFs);

    info!("Discord channel bridge starting");

    // Who this bot is decides what counts as being spoken to (a mention) and
    // which messages are its own. Asking Discord at boot, rather than taking
    // it as configuration, means the two can never disagree with the token.
    let http = twilight_http::Client::new(config.bot_token.as_str().to_string());
    let bot = http
        .current_user()
        .await
        .context("could not identify the bot; is DISCORD_BOT_TOKEN valid?")?
        .model()
        .await
        .context("could not read the bot's own user")?
        .id;
    info!(bot = %bot, "Identified Discord bot");

    let nats_connect_timeout = acp_nats::nats_connect_timeout(&SystemEnv);
    let nats_client = acp_nats::nats::connect(config.acp.nats(), nats_connect_timeout).await?;
    let js = async_nats::jetstream::new(nats_client.clone());

    let store = ChannelStore::ensure(&js, &config.channel_prefix).await?;
    seed_principals(&store, &config).await?;

    let inbound = open_inbound(
        &js,
        InboundSource {
            stream: &config.inbound_stream,
            durable: format!("{}-{}", constants::INBOUND_DURABLE, config.channel_prefix),
            filter_subject: Some(config.inbound_subject.clone()),
            claim_bucket: config.claim_bucket.clone(),
        },
    )
    .await
    .context("could not bind the Discord inbound source")?;

    let runtime = BridgeRuntime {
        service: ServiceName::ChannelBridgeDiscord,
        client_info: Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        acp: config.acp.clone(),
        agent_cwd: config.agent_cwd.clone(),
        store: &store,
        claims: &inbound.claims,
        account: &config.account,
        agent_id: &config.agent_id,
        inbound: parse::DiscordDecoder {
            bot,
            account: &config.account,
            triggers: &config.command_triggers,
        },
        outbound: DiscordOutbound::new(http),
    };
    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(runtime.run(nats_client, inbound.messages, shutdown_signal()))
        .await
        .map_err(anyhow::Error::from);

    if let Err(e) = trogon_telemetry::shutdown_otel() {
        error!(error = %e, "OpenTelemetry shutdown failed");
    }
    result
}

/// Seeded users are linked by their user endpoint, which is also the endpoint
/// of their direct messages with the bot (see `parse::DiscordInbound`).
async fn seed_principals(store: &ChannelStore, config: &BridgeConfig) -> anyhow::Result<()> {
    for user in &config.seed_users {
        let principal = PrincipalId::new(format!("{}-{user}", constants::CHANNEL))?;
        let endpoint = config.account.endpoint_for(&SafeToken::from(*user));
        store
            .link_endpoint(&principal, &PrincipalRecord { display_name: None }, &endpoint)
            .await?;
        info!(principal = %principal, endpoint = %endpoint, "Seeded principal");
    }
    Ok(())
}
