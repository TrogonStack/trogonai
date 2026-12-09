//! The binary symlinked as `cargo`, `make` and the like, in a directory that comes
//! first on an agent session's `PATH`: builds and tests wait for the budget, and
//! everything else runs the real program at once.
//!
//! A command already inside a lease (a build script calling `cargo`) runs directly,
//! so it never waits on budget its own lease holds. With no daemon on the socket the
//! command runs unmanaged rather than failing the session.

use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use trogon_std::env::{ReadEnv as _, SystemEnv};

use crate::{client, constants, ledger, sizing};

/// The program this binary was invoked as, when it is one it stands in for.
pub fn invoked_as() -> Option<String> {
    let argv0 = std::env::args_os().next()?;
    let name = Path::new(&argv0).file_name()?.to_str()?;
    constants::PROGRAMS.contains(&name).then(|| name.to_owned())
}

/// The real `name` on `PATH`: the first executable file that is not this binary.
fn real_program(name: &str) -> anyhow::Result<PathBuf> {
    let me = std::env::current_exe()?.metadata()?;
    let path = SystemEnv.var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0 && (m.dev(), m.ino()) != (me.dev(), me.ino()))
        })
        .ok_or_else(|| anyhow::anyhow!("host-budget: no {name} on PATH besides this shim"))
}

/// Runs the real program for `name` with this process's arguments; returns its exit code.
pub fn run(name: &str, socket: &Path, mask: libc::mode_t) -> anyhow::Result<i32> {
    let real = real_program(name)?;
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let exec_real = || -> anyhow::Result<i32> { Err(Command::new(&real).arg0(name).args(&args).exec().into()) };
    // A build with arguments that are not UTF-8 runs unmanaged, like any other command.
    let build = std::iter::once(Some(name.to_owned()))
        .chain(args.iter().map(|a| a.to_str().map(String::from)))
        .collect::<Option<Vec<String>>>()
        .filter(|argv| SystemEnv.var_os("HOSTBUDGET_LEASE").is_none() && sizing::is_build(argv));
    let Some(mut argv) = build else {
        return exec_real();
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let daemon = match runtime.block_on(client::connect(socket)) {
        Ok(daemon) => daemon,
        Err(e) => {
            client::notice(format_args!("{e:#}; running {name} unmanaged"));
            return exec_real();
        }
    };
    let cwd = std::env::current_dir()?;
    let size = sizing::size(&argv, &cwd);
    let req = ledger::Request {
        cpu: size.cpu,
        mem_mb: size.mem_mb,
        key: None,
        label: format!("{} {}", size.kind.name(), argv.join(" ")),
        cwd,
        target_dir: size.target_dir,
        fit: true,
    };
    argv[0] = real.to_string_lossy().into_owned();
    runtime.block_on(client::run_on(socket, daemon, req, &argv, mask))
}
