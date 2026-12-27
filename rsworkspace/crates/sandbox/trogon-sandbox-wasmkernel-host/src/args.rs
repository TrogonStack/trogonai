use std::path::PathBuf;

use trogon_sandbox_contract::Digest;
use trogon_sandbox_wasmkernel_protocol::FramePrefix;

use crate::allow_host::AllowHost;

/// Options named after a wasmkernel config key set that key.
#[derive(Debug, clap::Parser)]
#[command(version, about = "Runs one wasmkernel Linux sandbox for a lease")]
pub(crate) struct Args {
    /// Check the kernel set, the limits and the host by starting a sandbox and running a command, then report as JSON.
    #[arg(long, conflicts_with_all = ["state_dir", "restore"])]
    pub(crate) doctor: bool,
    /// Folder with smp.wasm, alpine.erofs and the SHA256SUMS that lists both.
    #[arg(long)]
    pub(crate) kernels: PathBuf,
    /// Digest the folder's SHA256SUMS must have, as sha256:<hex>.
    #[arg(long)]
    pub(crate) kernels_sha256: Digest,
    /// Folder shared by the hosts of one operator account: the compiled kernel and the prepared base.
    #[arg(long)]
    pub(crate) cache_dir: PathBuf,
    /// Folder of this lease alone. Saved states go here.
    #[arg(long, required_unless_present = "doctor")]
    pub(crate) state_dir: Option<PathBuf>,
    /// Start from this saved state instead of the prepared base.
    #[arg(long, requires = "restore_sha256")]
    pub(crate) restore: Option<PathBuf>,
    /// Digest the saved state must have, as sha256:<hex>.
    #[arg(long, requires = "restore")]
    pub(crate) restore_sha256: Option<Digest>,
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u32).range(1..=16))]
    pub(crate) cpus: u32,
    #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(u64).range(256..=4096))]
    pub(crate) memory_mib: u64,
    /// Shell script run once as root in the base every sandbox starts from.
    #[arg(long, default_value = "")]
    pub(crate) prepare: String,
    /// Host names `--prepare` may reach, as wasmkernel's `allow_hosts` takes them: exact, or `*.` for subdomains.
    /// Without any it has no network. A sandbox never has one.
    #[arg(long, value_delimiter = ',')]
    pub(crate) prepare_allow_hosts: Vec<AllowHost>,
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..))]
    pub(crate) prepare_time_limit_seconds: u64,
    /// Longest time limit a command may ask for.
    #[arg(long, default_value_t = 86_400, value_parser = clap::value_parser!(u64).range(1..))]
    pub(crate) max_time_limit_seconds: u64,
    /// Most bytes of each of stdout and stderr a command passes on.
    #[arg(long, default_value_t = 64 << 20, value_parser = clap::value_parser!(u64).range(1..))]
    pub(crate) max_output_bytes: u64,
    /// Largest file, and largest stdin of a command.
    #[arg(
        long,
        default_value_t = FramePrefix::MAX_PAYLOAD_BYTES as u64,
        value_parser = clap::value_parser!(u64).range(1..=FramePrefix::MAX_PAYLOAD_BYTES as u64),
    )]
    pub(crate) max_file_bytes: u64,
    /// Commands, file operations and saves at once.
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u32).range(1..=256))]
    pub(crate) max_running_per_sandbox: u32,
    /// Live tasks in the guest. wasmkernel needs at least 128 and 16 more for each CPU.
    #[arg(long, default_value_t = 512)]
    pub(crate) max_tasks: u32,
    /// Set by the host when it replaces itself to drop the inherited environment.
    #[arg(long, hide = true)]
    pub(crate) environment_cleared: bool,
}
