//! `host-budget run`: wait for budget, run the command, give the budget back.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::Context as _;
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::signal::unix::{SignalKind, signal};

use crate::attachment;
use crate::ledger::Request;
use crate::protocol::{self, ClientMsg, Reader, ServerMsg, Status};

/// A connection to the daemon, checked to belong to this user.
pub struct Daemon(Reader, OwnedWriteHalf);

pub async fn connect(socket: &Path) -> anyhow::Result<Daemon> {
    let stream = UnixStream::connect(socket).await.with_context(|| {
        format!(
            "no host-budget daemon on {} (start one with `host-budget serve`)",
            socket.display()
        )
    })?;
    anyhow::ensure!(
        stream.peer_cred()?.uid() == rustix::process::getuid().as_raw(),
        "unexpected daemon owner"
    );
    let (lines, w) = protocol::split(stream);
    Ok(Daemon(lines, w))
}

async fn reply(lines: &mut Reader) -> anyhow::Result<ServerMsg> {
    protocol::recv(lines).await?.context("daemon closed the connection")
}

pub async fn force_release(socket: &Path, lease: u64) -> anyhow::Result<()> {
    let Daemon(mut lines, mut w) = connect(socket).await?;
    protocol::send(&mut w, &ClientMsg::ForceRelease { lease }).await?;
    match reply(&mut lines).await? {
        ServerMsg::Released => Ok(()),
        ServerMsg::Refused { reason } => anyhow::bail!("{reason}"),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

pub async fn status(socket: &Path) -> anyhow::Result<Status> {
    let Daemon(mut lines, mut w) = connect(socket).await?;
    protocol::send(&mut w, &ClientMsg::Status).await?;
    match reply(&mut lines).await? {
        ServerMsg::Status(s) => Ok(s),
        other => anyhow::bail!("unexpected reply {other:?}"),
    }
}

/// Runs `argv` once the daemon grants `req`; returns the command's exit code.
pub async fn run(socket: &Path, req: Request, argv: &[String], mask: libc::mode_t) -> anyhow::Result<i32> {
    run_on(connect(socket).await?, req, argv, mask).await
}

/// [`run`] over a connection already made.
pub async fn run_on(daemon: Daemon, req: Request, argv: &[String], mask: libc::mode_t) -> anyhow::Result<i32> {
    let label = req.label.clone();
    let Daemon(mut lines, mut w) = daemon;
    protocol::send(&mut w, &ClientMsg::Acquire(req)).await?;
    let (lease, cpu, jobserver) = loop {
        match reply(&mut lines).await? {
            ServerMsg::Granted { lease, cpu, jobserver } => break (lease, cpu, jobserver),
            ServerMsg::Queued { lease, position } => {
                notice(format_args!("{label}: lease {lease} queued at position {position}"));
            }
            ServerMsg::Refused { reason } => {
                notice(format_args!("{label}: refused: {reason}"));
                return Ok(75); // EX_TEMPFAIL
            }
            other => anyhow::bail!("unexpected reply {other:?}"),
        }
    };

    let dir = tempfile::Builder::new()
        .prefix("hb-io-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let endpoint = dir.path().join("io");
    let listener = tokio::net::UnixListener::bind(&endpoint)?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut term = signal(SignalKind::terminate())?;
    protocol::send(&mut w, &ClientMsg::Launch { endpoint }).await?;
    let mut attachment_dir = Some(dir);
    loop {
        tokio::select! {
            result = listener.accept(), if attachment_dir.is_some() => {
                let (stream, _) = result?;
                anyhow::ensure!(stream.peer_cred()?.uid() == rustix::process::getuid().as_raw(), "unexpected command owner");
                let stream = stream.into_std()?;
                stream.set_nonblocking(false)?;
                let spec = attachment::CommandSpec::new(argv, lease, cpu, jobserver.clone(), mask)?;
                tokio::task::spawn_blocking(move || attachment::send(stream, spec)).await??;
                drop(attachment_dir.take());
            }
            result = reply(&mut lines) => match result? {
                ServerMsg::Exited { code } => return Ok(code),
                ServerMsg::Failed { reason } => anyhow::bail!("{reason}"),
                msg => anyhow::bail!("unexpected reply {msg:?}"),
            },
            _ = int.recv() => protocol::send(&mut w, &ClientMsg::Signal { signal: libc::SIGINT }).await?,
            _ = term.recv() => protocol::send(&mut w, &ClientMsg::Signal { signal: libc::SIGTERM }).await?,
        }
    }
}

/// Tells the person running a command why it waits, did not run, or runs unmanaged.
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "the caller reads this on its terminal")
)]
pub fn notice(msg: std::fmt::Arguments<'_>) {
    eprintln!("host-budget: {msg}");
}
