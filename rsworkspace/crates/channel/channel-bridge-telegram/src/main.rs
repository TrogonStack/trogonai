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

mod config;
mod constants;
mod outbound;
mod parse;

#[cfg(test)]
mod main_tests;
#[cfg(test)]
mod pipeline_tests;

use {
    agent_client_protocol::v1::schema::Implementation,
    anyhow::Context as _,
    channel_acp_port::{BridgeRuntime, InboundSource, open_inbound},
    config::BridgeConfig,
    outbound::TelegramOutbound,
    teloxide::Bot,
    tracing::{error, info},
    trogon_channel::store::PrincipalRecord,
    trogon_channel::{ChannelStore, PrincipalId, SafeToken},
    trogon_nats::jetstream::{ClaimResolver, NatsObjectStore},
    trogon_std::env::SystemEnv,
    trogon_std::fs::SystemFs,
    trogon_std::signal::shutdown_signal,
    trogon_telemetry::ServiceName,
};

#[tokio::main]
#[cfg_attr(coverage_nightly, coverage(off))]
async fn main() -> anyhow::Result<()> {
    let config = BridgeConfig::from_env(&SystemEnv)?;
    trogon_telemetry::init_logger(ServiceName::ChannelBridgeTelegram, [], &SystemEnv, &SystemFs);

    info!("Telegram channel bridge starting");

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
            filter_subject: None,
            claim_bucket: config.claim_bucket.clone(),
        },
    )
    .await
    .context("could not bind the Telegram inbound source")?;

    let bot = Bot::new(config.bot_token.as_str());

    let local = tokio::task::LocalSet::new();
    let result = local
        .run_until(run(
            nats_client,
            store,
            inbound.claims,
            inbound.messages,
            bot,
            config,
            shutdown_signal(),
        ))
        .await;

    if let Err(e) = trogon_telemetry::shutdown_otel() {
        error!(error = %e, "OpenTelemetry shutdown failed");
    }
    result
}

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

/// Serve until shutdown with Telegram's halves plugged into the shared runtime.
async fn run<M, S>(
    nats_client: async_nats::Client,
    store: ChannelStore,
    claims: ClaimResolver<NatsObjectStore>,
    messages: M,
    bot: Bot,
    config: BridgeConfig,
    shutdown: S,
) -> anyhow::Result<()>
where
    M: futures::Stream<
            Item = Result<async_nats::jetstream::Message, async_nats::jetstream::consumer::pull::MessagesError>,
        > + Unpin,
    S: std::future::Future<Output = ()>,
{
    BridgeRuntime {
        service: ServiceName::ChannelBridgeTelegram,
        client_info: Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        acp: config.acp.clone(),
        agent_cwd: config.agent_cwd.clone(),
        store: &store,
        claims: &claims,
        account: &config.account,
        agent_id: &config.agent_id,
        inbound: parse::TelegramDecoder {
            account: &config.account,
            triggers: &config.command_triggers,
        },
        outbound: TelegramOutbound::new(bot),
    }
    .run(nats_client, messages, shutdown)
    .await?;
    Ok(())
}
