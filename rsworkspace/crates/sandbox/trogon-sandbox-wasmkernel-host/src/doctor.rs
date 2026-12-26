mod available;
mod unavailable;

use std::io::{self, Write as _};
use std::process::ExitCode;

use serde::Serialize;
use wasmkernel_sandbox::{Exit, Limits};

use crate::args::Args;
use crate::constants::BACKEND;
use crate::host_error::HostError;
use crate::private_dir::PrivateDir;
use crate::{kernels, logs, sandbox};
use available::Available;
use unavailable::Unavailable;

/// Starts a sandbox as a lease would, runs a command in it, and prints one line of JSON.
pub(crate) fn report(args: &Args) -> ExitCode {
    let (printed, code) = match examine(args) {
        Ok(available) => (print(&available), ExitCode::SUCCESS),
        Err(e) => {
            let unavailable = Unavailable {
                backend: BACKEND,
                available: false,
                reason: e.to_string(),
            };
            (print(&unavailable), ExitCode::FAILURE)
        }
    };
    match printed {
        Ok(()) => code,
        Err(e) => logs::failure(&e.into()),
    }
}

fn examine(args: &Args) -> Result<Available, HostError> {
    let kernels = kernels::load(&args.kernels, &args.kernels_sha256)?;
    let cache_dir = PrivateDir::open(&args.cache_dir)?;
    let (kernel_sha256, image_sha256) = (kernels.kernel_sha256().into(), kernels.image_sha256().into());
    let sandbox = sandbox::start(args, kernels, cache_dir.path(), None)?;
    match sandbox.run("true", Limits::default())?.exit {
        Exit::Status(0) => {}
        exit => return Err(HostError::Doctor(exit)),
    }
    sandbox.snapshot()?;
    Ok(Available {
        backend: BACKEND,
        available: true,
        guest_arch: "arm64",
        kernel_sha256,
        image_sha256,
        cpus: args.cpus,
        memory_mib: args.memory_mib,
        egress: "none",
        save: true,
    })
}

fn print(report: &impl Serialize) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, report)?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}
