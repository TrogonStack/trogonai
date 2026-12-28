use std::convert::Infallible;
use std::env;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::process::Command;

use trogon_std::env::{EnumerateEnv as _, SystemEnv};

use crate::args::Args;

/// Replaces this process with itself and no environment. wasmkernel reads variables of its own, and a worker's
/// variables can hold credentials. A replaced process also shows none to others that may look at it, which removing
/// the variables one by one would not achieve.
pub(crate) fn clear(args: &Args) -> io::Result<()> {
    if args.environment_cleared || SystemEnv.vars_os().is_empty() {
        return Ok(());
    }
    let replaced: Result<Infallible, io::Error> = Err(Command::new(env::current_exe()?)
        .args(env::args_os().skip(1))
        .arg("--environment-cleared")
        .env_clear()
        .exec());
    replaced.map(|never| match never {})
}
