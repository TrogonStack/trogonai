use std::num::NonZeroU32;
use std::path::PathBuf;

use trogon_sandbox_contract::WorkerId;
use trogon_sandbox_observability::ObservabilityArgs;
use trogon_sandbox_wasmkernel_worker::{TemplateName, WasmkernelConfig};

use crate::host_args::HostArgs;

#[derive(Debug, clap::Parser)]
#[command(
    name = "trogon-sandbox-wasmkernel-worker",
    about = "Leases wasmkernel Linux sandboxes, one host process for each",
    after_help = "Run 'doctor --help' to check the host, the kernel set and the limits."
)]
pub(crate) struct Args {
    #[arg(long, env = "TROGON_SANDBOX_NATS_URL", default_value = "nats://127.0.0.1:4222")]
    pub(crate) nats_url: String,
    /// NATS user credentials file, holding a user JWT and its seed, for a server that uses
    /// JWT accounts. Unset connects with whatever userinfo `--nats-url` carries.
    #[arg(long, env = "TROGON_SANDBOX_NATS_CREDS_FILE")]
    pub(crate) nats_creds_file: Option<PathBuf>,
    /// Image name a lease gives to get this worker's sandbox. Nothing is pulled by it.
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_TEMPLATE", default_value = "alpine")]
    template: TemplateName,
    #[command(flatten)]
    host: HostArgs,
    /// Folder of this worker alone: its ledger and the folders of its leases.
    #[arg(
        long,
        env = "TROGON_SANDBOX_WASMKERNEL_STATE_DIR",
        default_value = "/var/lib/trogon-sandbox-wasmkernel/state"
    )]
    state_dir: PathBuf,
    /// Each lease takes `--memory-mib` and up to `--cpus` CPUs of this machine.
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_MAX_LEASES", default_value = "4")]
    max_leases: NonZeroU32,
    #[arg(long, env = "TROGON_SANDBOX_WORKER_ID")]
    worker_id: Option<WorkerId>,
    #[command(flatten)]
    pub(crate) observability: ObservabilityArgs,
}

impl Args {
    pub(crate) fn config(&self) -> WasmkernelConfig {
        WasmkernelConfig {
            template: self.template.clone(),
            host: self.host.program(),
            state_dir: self.state_dir.clone(),
            max_leases: self.max_leases,
            worker_id: self.worker_id.clone(),
        }
    }
}
