use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use trogon_sandbox_wasmkernel_protocol::{Capacities, HostMessage, Opened, OutputLimit, TimeLimit};
use wasmkernel_sandbox::{Sandbox, State};

use crate::args::Args;
use crate::constants::SANDBOX_CHECK_INTERVAL;
use crate::host_error::HostError;
use crate::private_dir::PrivateDir;
use crate::requests::Requests;
use crate::worker_link::{WorkerLink, hello};
use crate::{kernels, sandbox, saved_state};

/// Serves the worker until it closes stdin, which ends the process, or until the sandbox ends.
pub(crate) fn serve(args: &Args) -> Result<(), HostError> {
    let link = WorkerLink::default();
    link.send(hello());
    let served = serve_on(args, &link);
    if let Err(e) = &served {
        link.send_error(None, e.code(), e.to_string());
    }
    served
}

fn serve_on(args: &Args, link: &WorkerLink) -> Result<(), HostError> {
    let messages = link.listen()?;
    let began = Instant::now();
    let capacities = capacities(args)?;
    let kernels = kernels::load(&args.kernels, &args.kernels_sha256)?;
    let cache_dir = PrivateDir::open(&args.cache_dir)?;
    let state_dir = PrivateDir::open(args.state_dir.as_deref().ok_or(HostError::NoStateDir)?)?;
    let _held = state_dir.lock()?;
    let saved = match (&args.restore, &args.restore_sha256) {
        (Some(file), Some(expected)) => Some(saved_state::load(file, expected, args.memory_mib, &state_dir)?),
        _ => None,
    };
    let opened = match saved {
        Some(_) => Opened::Restored,
        None => Opened::Fresh,
    };
    let sandbox = sandbox::start(args, kernels, cache_dir.path(), saved)?;
    tracing::info!(?opened, millis = began.elapsed().as_millis(), "the sandbox runs");

    let requests = Requests::new(sandbox.clone(), state_dir, capacities, link.clone());
    link.send(HostMessage::Ready { opened, capacities });
    let mut check = Instant::now() + SANDBOX_CHECK_INTERVAL;
    loop {
        match messages.recv_timeout(check.saturating_duration_since(Instant::now())) {
            Ok(frame) => requests.start(frame),
            Err(RecvTimeoutError::Timeout) => {
                ended(&sandbox)?;
                check = Instant::now() + SANDBOX_CHECK_INTERVAL;
            }
            // The reader ends the process itself.
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// An error once the guest has shut itself down or its kernel has stopped.
fn ended(sandbox: &Sandbox) -> Result<(), HostError> {
    match sandbox.state()? {
        State::Ended(reason) => Err(HostError::Ended(reason)),
        _ => Ok(()),
    }
}

fn capacities(args: &Args) -> Result<Capacities, HostError> {
    Ok(Capacities {
        cpus: args.cpus,
        memory_mib: args.memory_mib,
        max_running_per_sandbox: args.max_running_per_sandbox,
        max_time_limit_ms: TimeLimit::new(Duration::from_secs(args.max_time_limit_seconds))?,
        max_output_bytes: OutputLimit::new(args.max_output_bytes),
        max_file_bytes: args.max_file_bytes,
    })
}
