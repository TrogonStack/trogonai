use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use wasmkernel_sandbox::{
    Config, CpuEngine, Egress, HostLimits, Idle, IdleAction, KernelSet, Kernels, Opened, OwnerSpec, Sandbox, Sandboxes,
    Snapshot,
};

use crate::args::Args;
use crate::constants::{DEFAULT_TIME_LIMIT, LEASE};
use crate::host_error::HostError;

/// Starts the sandbox of this process, from `saved` or from the prepared base.
pub(crate) fn start(
    args: &Args,
    kernels: KernelSet,
    cache_dir: &Path,
    saved: Option<Snapshot>,
) -> Result<Sandbox, HostError> {
    let config = config(args, kernels, cache_dir);
    if saved.is_none() {
        prepare_base(args, &config)?;
    }
    let sandboxes = Sandboxes::new(config)?;
    let owner = sandboxes.owner(OwnerSpec {
        save_key: LEASE.into(),
        labels: Vec::new(),
    })?;
    if let Some(saved) = saved {
        return Ok(owner.open_from(LEASE, Arc::new(saved))?);
    }
    let sandbox = owner.open(LEASE)?;
    // wasmkernel prefers a saved state of the same name over the base.
    if sandbox.opened() != Some(Opened::Fresh) {
        return Err(HostError::ForeignSave);
    }
    Ok(sandbox)
}

/// Builds the base with the network `--prepare` was given, unless the cache has it.
///
/// The machine that has this network runs the operator's script alone and is gone before the lease's sandbox starts
/// from the base. That one is made from a config without a network, so no rule stands between a lease and these hosts
/// that could be got around.
fn prepare_base(args: &Args, config: &Config) -> Result<(), HostError> {
    if args.prepare.is_empty() || args.prepare_allow_hosts.is_empty() {
        return Ok(());
    }
    let sandboxes = Sandboxes::new(Config {
        egress: Egress::allow_hosts(args.prepare_allow_hosts.iter().cloned()),
        ..config.clone()
    })?;
    sandboxes.prepare()?;
    sandboxes.shutdown();
    Ok(())
}

fn config(args: &Args, kernels: KernelSet, cache_dir: &Path) -> Config {
    let max_time_limit = Duration::from_secs(args.max_time_limit_seconds);
    let limits = HostLimits {
        max_sandboxes: 1,
        max_sandboxes_per_owner: 1,
        concurrent_starts: 1,
        max_running_per_sandbox: args.max_running_per_sandbox as usize,
        default_time_limit: DEFAULT_TIME_LIMIT.min(max_time_limit),
        max_time_limit,
        max_output_bytes: usize::try_from(args.max_output_bytes).unwrap_or(usize::MAX),
        max_file_bytes: usize::try_from(args.max_file_bytes).unwrap_or(usize::MAX),
        max_tasks: args.max_tasks,
        ..HostLimits::default()
    };
    Config {
        kernels: Kernels::Set(kernels),
        cpus: args.cpus,
        memory_mib: args.memory_mib,
        prepare: args.prepare.clone(),
        prepare_time_limit: Duration::from_secs(args.prepare_time_limit_seconds),
        cache_dir: Some(cache_dir.to_path_buf()),
        // Hosts share the prepared base this way. The lease's own saves never go here: nothing calls wasmkernel's
        // `save`, and an idle sandbox is not suspended.
        save_dir: Some(cache_dir.to_path_buf()),
        idle: Idle {
            timeout: None,
            action: IdleAction::Stop,
        },
        egress: Egress::None,
        // The native lane is experimental and runs guest code outside WebAssembly.
        cpu_engine: CpuEngine::Kwemu,
        // A sandbox with a data disk cannot be saved to a file of its own, and a host that starts deletes the live
        // disks of the others in a shared `save_dir`.
        data_disk_mib: None,
        limits,
        ..Config::default()
    }
}
