use anyhow::{Result, bail};
use board_client::{BoardClient, trogonai::board::v1alpha1::*};
use clap::{Args, Subcommand};
use serde_json::Value;

/// The gateway integration a binding or poison record belongs to.
#[derive(Args)]
pub(super) struct Integration {
    /// Provider of the integration, such as `slack` or `github`.
    #[arg(long)]
    source: String,
    /// Integration identity within the provider.
    #[arg(long = "integration")]
    integration_id: String,
}

/// A provider location: a Slack channel or a GitHub repository.
#[derive(Args)]
pub(super) struct Location {
    #[arg(long, requires = "channel", conflicts_with = "repository")]
    team: Option<String>,
    #[arg(long, requires = "team")]
    channel: Option<String>,
    #[arg(long, required_unless_present = "channel")]
    repository: Option<u64>,
}

impl Integration {
    fn message(self) -> GatewayIntegration {
        GatewayIntegration {
            source: self.source,
            integration_id: self.integration_id,
            ..Default::default()
        }
    }
}

impl Location {
    fn message(self) -> Result<GatewayLocation> {
        let location = match (self.team, self.channel, self.repository) {
            (Some(team_id), Some(channel_id), None) => {
                gateway_location::Location::SlackChannel(Box::new(GatewaySlackChannel {
                    team_id,
                    channel_id,
                    ..Default::default()
                }))
            }
            (None, None, Some(repository_id)) => {
                gateway_location::Location::GithubRepository(Box::new(GatewayGitHubRepository {
                    repository_id,
                    ..Default::default()
                }))
            }
            _ => bail!("name a Slack channel with --team and --channel, or a GitHub repository with --repository"),
        };
        Ok(GatewayLocation {
            location: Some(location),
            ..Default::default()
        })
    }
}

#[derive(Subcommand)]
pub(super) enum Operation {
    /// Bind a provider location to the selected board.
    Bind {
        #[command(flatten)]
        integration: Integration,
        #[command(flatten)]
        location: Location,
    },
    /// Remove the binding of a provider location from the selected board.
    Unbind {
        #[command(flatten)]
        integration: Integration,
        #[command(flatten)]
        location: Location,
    },
    /// List the provider locations bound to the selected board.
    Bindings,
    /// Manage the poison records an integration kept.
    Poison {
        #[command(subcommand)]
        operation: PoisonOperation,
    },
}

#[derive(Subcommand)]
pub(super) enum PoisonOperation {
    /// List the open poison records of an integration.
    List {
        #[command(flatten)]
        integration: Integration,
    },
    /// Resolve a poison record without running its delivery again.
    Dismiss {
        #[command(flatten)]
        integration: Integration,
        delivery_id: String,
        /// Only act on the record kept at this time, as listed.
        #[arg(long)]
        recorded_at_ms: Option<u64>,
    },
    /// Run a poison record's delivery again through the running ingress.
    Replay {
        #[command(flatten)]
        integration: Integration,
        delivery_id: String,
        /// Only act on the record kept at this time, as listed.
        #[arg(long)]
        recorded_at_ms: Option<u64>,
    },
}

impl Operation {
    /// Poison records belong to the tenant, not to a board.
    pub(super) fn is_tenant_scoped(&self) -> bool {
        matches!(self, Self::Poison { .. })
    }

    pub(super) async fn run(self, rpc: &BoardClient, board: &str) -> Result<Value> {
        let board_id = board.to_owned();
        Ok(match self {
            Self::Bind { integration, location } => serde_json::to_value(
                rpc.bind_gateway_location(BindGatewayLocationRequest {
                    board_id,
                    integration: buffa::MessageField::some(integration.message()),
                    location: buffa::MessageField::some(location.message()?),
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Unbind { integration, location } => serde_json::to_value(
                rpc.unbind_gateway_location(UnbindGatewayLocationRequest {
                    board_id,
                    integration: buffa::MessageField::some(integration.message()),
                    location: buffa::MessageField::some(location.message()?),
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Bindings => serde_json::to_value(
                rpc.list_gateway_bindings(ListGatewayBindingsRequest {
                    board_id,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Poison { operation } => operation.run(rpc).await?,
        })
    }
}

impl PoisonOperation {
    async fn run(self, rpc: &BoardClient) -> Result<Value> {
        Ok(match self {
            Self::List { integration } => serde_json::to_value(
                rpc.list_gateway_poison_records(ListGatewayPoisonRecordsRequest {
                    source: integration.source,
                    integration_id: integration.integration_id,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Dismiss {
                integration,
                delivery_id,
                recorded_at_ms,
            } => serde_json::to_value(
                rpc.dismiss_gateway_poison_record(DismissGatewayPoisonRecordRequest {
                    source: integration.source,
                    integration_id: integration.integration_id,
                    delivery_id,
                    recorded_at_ms,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
            Self::Replay {
                integration,
                delivery_id,
                recorded_at_ms,
            } => serde_json::to_value(
                rpc.replay_gateway_poison_record(ReplayGatewayPoisonRecordRequest {
                    source: integration.source,
                    integration_id: integration.integration_id,
                    delivery_id,
                    recorded_at_ms,
                    ..Default::default()
                })
                .await?
                .into_owned(),
            )?,
        })
    }
}
