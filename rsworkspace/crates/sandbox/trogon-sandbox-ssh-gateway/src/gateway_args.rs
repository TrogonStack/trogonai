use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::path::PathBuf;

use clap::Parser;
use trogon_sandbox_auth::{ApiKeyBucket, DEFAULT_BUCKET};
use trogon_sandbox_contract::{PullSecretId, TenantId};
use trogon_sandbox_observability::ObservabilityArgs;

use crate::DEFAULT_HOST_KEY_PATH;

/// Command line flags of the gateway binary.
#[derive(Parser, Debug)]
#[command(name = "trogon-sandbox-ssh-gateway")]
#[command(about = "SSH gateway exposing per-lease ephemeral sessions tunneled over NATS")]
pub struct GatewayArgs {
    #[arg(long, default_value = "0.0.0.0:2222")]
    pub listen: SocketAddr,

    #[arg(long, env = "SANDBOX_API_KEY_BUCKET", default_value = DEFAULT_BUCKET)]
    pub api_key_bucket: ApiKeyBucket,

    #[arg(long, env = "NATS_URL")]
    pub nats_url: String,

    /// NATS user credentials file, holding a user JWT and its seed, for a server that uses
    /// JWT accounts. Unset connects with whatever userinfo `--nats-url` carries.
    #[arg(long, env = "SANDBOX_NATS_CREDS_FILE")]
    pub nats_creds_file: Option<std::path::PathBuf>,

    /// Where the credential broker listens, when it is not on the NATS server of `--nats-url`.
    #[arg(long, env = "SANDBOX_CREDENTIAL_BROKER_URL")]
    pub credential_broker_url: Option<String>,

    #[arg(long, env = "SANDBOX_SSH_PULL_SECRET_ID", default_value = "ssh-gateway")]
    pub ssh_pull_secret_id: PullSecretId,

    #[arg(long, env = "SANDBOX_SSH_GATEWAY_TENANT", default_value = "platform")]
    pub ssh_gateway_tenant: TenantId,

    #[arg(long, default_value = DEFAULT_HOST_KEY_PATH)]
    pub host_key_path: PathBuf,

    #[arg(long, default_value = "100")]
    pub max_connections: NonZeroUsize,

    /// Development-only: lets the gateway start without a dispatch signing key, so ssh attach and
    /// detach are sent unsigned. Without it a missing `SANDBOX_DISPATCH_SIGNING_KEY` or
    /// `SANDBOX_DISPATCH_SIGNING_KEY_FILE` stops the gateway at startup.
    #[arg(long, env = "SANDBOX_ALLOW_UNSIGNED_DISPATCH", default_value_t = false)]
    pub allow_unsigned_dispatch: bool,

    #[command(flatten)]
    pub observability: ObservabilityArgs,
}
