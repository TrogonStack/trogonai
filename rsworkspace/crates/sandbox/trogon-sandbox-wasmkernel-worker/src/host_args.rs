use std::path::PathBuf;

use trogon_sandbox_contract::{Digest, DomainPattern};
use trogon_sandbox_wasmkernel_worker::HostProgram;

/// Options every host gets. They have the host's own names, which are those of the wasmkernel config keys they set.
#[derive(Debug, clap::Args)]
pub(crate) struct HostArgs {
    /// Path of trogon-sandbox-wasmkernel-host.
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_HOST_BINARY")]
    host_binary: PathBuf,
    /// Folder with smp.wasm, alpine.erofs and the SHA256SUMS that lists both.
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_KERNELS")]
    kernels: PathBuf,
    /// Digest the folder's SHA256SUMS must have, as sha256:<hex>.
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_KERNELS_SHA256")]
    kernels_sha256: Digest,
    /// Folder shared by the hosts, with the compiled kernel and the prepared base. The hosts run what it holds, so no
    /// other account may write to it.
    #[arg(
        long,
        env = "TROGON_SANDBOX_WASMKERNEL_CACHE_DIR",
        default_value = "/var/lib/trogon-sandbox-wasmkernel/cache"
    )]
    cache_dir: PathBuf,
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_CPUS", default_value_t = 2, value_parser = clap::value_parser!(u32).range(1..=16))]
    cpus: u32,
    /// Memory of each sandbox. Its files live in it too.
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_MEMORY_MIB", default_value_t = 512, value_parser = clap::value_parser!(u32).range(256..=4096))]
    memory_mib: u32,
    /// Shell script run once as root in the base every sandbox starts from.
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_PREPARE", default_value = "")]
    prepare: String,
    /// Host names `--prepare` may reach, separated by commas: exact, or `*.` for subdomains. The sandboxes have no
    /// network either way.
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_PREPARE_ALLOW_HOSTS", value_delimiter = ',')]
    prepare_allow_hosts: Vec<DomainPattern>,
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_PREPARE_TIME_LIMIT_SECONDS", default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..))]
    prepare_time_limit_seconds: u64,
    /// Longest timeout a command may ask for.
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_MAX_TIME_LIMIT_SECONDS", default_value_t = 86_400, value_parser = clap::value_parser!(u64).range(1..))]
    max_time_limit_seconds: u64,
    /// Commands and file operations of one sandbox at once. Three of them are kept free of commands.
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_MAX_RUNNING_PER_SANDBOX", default_value_t = 16, value_parser = clap::value_parser!(u32).range(4..=256))]
    max_running_per_sandbox: u32,
    /// Live tasks of one sandbox. wasmkernel needs at least 128 and 16 more for each CPU.
    #[arg(long, env = "TROGON_SANDBOX_WASMKERNEL_MAX_TASKS", default_value_t = 512)]
    max_tasks: u32,
}

impl HostArgs {
    pub(crate) fn program(&self) -> HostProgram {
        HostProgram {
            binary: self.host_binary.clone(),
            kernels: self.kernels.clone(),
            kernels_sha256: self.kernels_sha256.clone(),
            cache_dir: self.cache_dir.clone(),
            cpus: self.cpus,
            memory_mib: self.memory_mib,
            prepare: self.prepare.clone(),
            prepare_allow_hosts: self.prepare_allow_hosts.clone(),
            prepare_time_limit_seconds: self.prepare_time_limit_seconds,
            max_time_limit_seconds: self.max_time_limit_seconds,
            max_running_per_sandbox: self.max_running_per_sandbox,
            max_tasks: self.max_tasks,
        }
    }
}
