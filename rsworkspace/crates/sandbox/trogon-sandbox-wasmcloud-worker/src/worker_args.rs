use std::path::PathBuf;

use clap::Parser;
use trogon_sandbox_observability::ObservabilityArgs;

use crate::constants::{DEFAULT_HOST_FRESHNESS_SECS, DEFAULT_PUBLISH_REGISTRY, DEFAULT_RUNNER_DIR};
use crate::{ArgsError, ControlKind, PublishTarget};

/// Command line and environment configuration of the worker.
#[derive(Parser, Debug)]
#[command(
    version,
    about = "Sandbox wasmCloud worker: runs a WASI p3 command component as a workload on a wasmCloud host"
)]
pub struct WorkerArgs {
    /// Journal for the tenant and attempt each lease belongs to, so the dispatch fence survives a
    /// restart. Unset keeps it in memory.
    #[arg(long, env = "SANDBOX_DISPATCH_FENCE_FILE")]
    pub dispatch_fence_file: Option<PathBuf>,

    /// Durable ledger of the attempts the worker took. It keeps the worker id across restarts and
    /// tells startup which workloads still need deleting.
    #[arg(long, env = "SANDBOX_WASMCLOUD_DISPATCH_LEDGER_FILE")]
    pub dispatch_ledger_file: PathBuf,

    /// NATS server the worker serves leases from.
    #[arg(long, env = "SANDBOX_NATS_URL", default_value = "nats://127.0.0.1:4222")]
    pub nats_url: String,
    /// NATS user credentials file, holding a user JWT and its seed, for a server that uses
    /// JWT accounts. Unset connects with whatever userinfo `--nats-url` carries.
    #[arg(long, env = "SANDBOX_NATS_CREDS_FILE")]
    pub nats_creds_file: Option<std::path::PathBuf>,

    /// The worker id to take when the ledger names none yet.
    #[arg(long, env = "SANDBOX_WORKER_ID")]
    pub worker_id: Option<String>,

    /// How many leases the worker holds at once, counting the ones it has not finished cleaning up.
    #[arg(long, env = "SANDBOX_MAX_CONCURRENT_LEASES", default_value_t = 4)]
    pub max_concurrent_leases: u32,

    /// The control plane workloads are placed through.
    #[arg(long, env = "SANDBOX_WASMCLOUD_CONTROL", value_enum, default_value_t = ControlKind::Desktop)]
    pub control: ControlKind,

    /// The Desktop control socket. Defaults to
    /// `$HOME/Library/Application Support/Cosmonic/cosmonicd.sock`.
    #[arg(long, env = "SANDBOX_WASMCLOUD_DESKTOP_SOCKET")]
    pub desktop_socket: Option<PathBuf>,

    /// The NATS server the washlet is on, for `--control nats`. Defaults to `--nats-url`, and may
    /// differ from it.
    #[arg(long, env = "SANDBOX_WASMCLOUD_HOST_NATS_URL")]
    pub host_nats_url: Option<String>,

    /// The washlet to place on, for `--control nats`: its host id.
    #[arg(long, env = "SANDBOX_WASMCLOUD_HOST_ID", conflicts_with = "host_group")]
    pub host_id: Option<String>,

    /// The host group to place in, for `--control nats`: the host with the most recent fresh
    /// heartbeat in it.
    #[arg(long, env = "SANDBOX_WASMCLOUD_HOST_GROUP")]
    pub host_group: Option<String>,

    /// How recently a host must have sent a heartbeat to be placed on, in seconds.
    #[arg(long, env = "SANDBOX_WASMCLOUD_HOST_FRESHNESS_SECS", default_value_t = DEFAULT_HOST_FRESHNESS_SECS)]
    pub host_freshness_secs: u64,

    /// Base URL of the ingress the runner is reached through.
    #[arg(long, env = "SANDBOX_WASMCLOUD_INGRESS_URL")]
    pub ingress_url: Option<String>,

    /// The ingress domain workload hosts are labels of.
    #[arg(long, env = "SANDBOX_WASMCLOUD_INGRESS_DOMAIN", default_value = "localhost")]
    pub ingress_domain: String,

    /// Where composed guests are published, as `host[:port]/prefix`. The prefix has a segment of its
    /// own because the host's registry accepts no single-segment repository.
    #[arg(long, env = "SANDBOX_WASMCLOUD_PUBLISH_REGISTRY", default_value = DEFAULT_PUBLISH_REGISTRY)]
    pub publish_registry: PublishTarget,

    /// Guest registries explicitly allowed to use a loopback address or the publish registry.
    #[arg(long, env = "SANDBOX_WASMCLOUD_GUEST_REGISTRY_ALLOW", value_delimiter = ',')]
    pub guest_registry_allow: Vec<String>,

    /// The host namespace the worker owns. Startup deletes the annotated workloads in it that no
    /// attempt claims, so no other writer may use it.
    #[arg(long, env = "SANDBOX_WASMCLOUD_NAMESPACE", default_value = "trogon-sandbox")]
    pub namespace: String,

    /// Lets the host run the images this worker publishes, which are not signed.
    #[arg(long, env = "SANDBOX_WASMCLOUD_ALLOW_UNSIGNED")]
    pub allow_unsigned: bool,

    /// Where the built runner and stdio components are.
    #[arg(long, env = "SANDBOX_WASMCLOUD_RUNNER_DIR", default_value = DEFAULT_RUNNER_DIR)]
    pub runner_dir: PathBuf,

    #[command(flatten)]
    pub observability: ObservabilityArgs,
}

impl WorkerArgs {
    /// Refuses flag combinations that cannot work, before anything is connected.
    pub fn validate(&self) -> Result<(), ArgsError> {
        match self.control {
            ControlKind::Desktop => {
                if self.host_id.is_some() || self.host_group.is_some() || self.host_nats_url.is_some() {
                    return Err(ArgsError::NatsFlagsWithDesktop);
                }
            }
            ControlKind::Nats => {
                if self.desktop_socket.is_some() {
                    return Err(ArgsError::DesktopSocketWithNats);
                }
                if self.host_id.is_none() && self.host_group.is_none() {
                    return Err(ArgsError::NoHostSelection);
                }
                if self.host_freshness_secs == 0 {
                    return Err(ArgsError::ZeroFreshness);
                }
                if self.host_group.is_some() && self.ingress_url.as_deref().is_none_or(|url| url.trim().is_empty()) {
                    return Err(ArgsError::SharedIngressRequired);
                }
            }
        }
        Ok(())
    }
}
