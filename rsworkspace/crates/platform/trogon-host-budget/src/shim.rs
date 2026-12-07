//! The binary symlinked as `cargo`, `make` and the like, in a directory that comes
//! first on an agent session's `PATH`: builds and tests wait for the budget, and
//! everything else runs the real program at once.
//!
//! A command already inside a lease (a build script calling `cargo`) runs directly,
//! so it never waits on budget its own lease holds. With no daemon on the socket the
//! command runs unmanaged rather than failing the session.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{client, host, ledger, sizing};

/// The program this binary was invoked as, when it is one it stands in for.
pub fn invoked_as() -> Option<String> {
    let argv0 = std::env::args_os().next()?;
    let name = Path::new(&argv0).file_name()?.to_str()?;
    sizing::PROGRAMS.contains(&name).then(|| name.to_owned())
}

/// The real `name` on `PATH`, skipping this binary.
fn real_program(name: &str) -> anyhow::Result<PathBuf> {
    let me = std::env::current_exe()?.canonicalize()?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file() && p.canonicalize().is_ok_and(|c| c != me))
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
        .filter(|argv| std::env::var_os("HOSTBUDGET_LEASE").is_none() && sizing::is_build(argv));
    let Some(mut argv) = build else {
        return exec_real();
    };
    if std::os::unix::net::UnixStream::connect(socket).is_err() {
        eprintln!(
            "host-budget: no daemon on {}; running {name} unmanaged",
            socket.display()
        );
        return exec_real();
    }
    let cwd = std::env::current_dir()?;
    let size = sizing::size(&argv, &cwd, host::cpu_count());
    let req = ledger::Request {
        cpu: size.cpu,
        mem_mb: size.mem_mb,
        key: None,
        label: format!("{} {}", size.kind.name(), argv.join(" ")),
        cwd,
        fit: true,
    };
    argv[0] = real.to_string_lossy().into_owned();
    tokio::runtime::Runtime::new()?.block_on(client::run(socket, req, &argv, mask))
}
