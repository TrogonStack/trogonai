use std::path::Path;
use std::process::Stdio;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::Child;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_wasmkernel_protocol::{Capacities, Frame, HostMessage, Opened, ProtocolVersion, WorkerMessage};

use crate::constants::{EXIT_GRACE, GONE_LIMIT};
use crate::host::host_link::{read_frame, write_frame};
use crate::host::{HostError, HostLink, HostProgram};

/// A running host. It ends when its lease does, at the latest when this is dropped.
pub(crate) struct HostProcess {
    link: HostLink,
    capacities: Capacities,
    stop: CancellationToken,
    ended: watch::Receiver<bool>,
}

impl HostProcess {
    /// Starts a host for the lease that `closing` ends and returns once its sandbox runs. A start that fails returns
    /// after the process is gone.
    pub(crate) async fn start(
        program: &HostProgram,
        state_dir: &Path,
        closing: &CancellationToken,
    ) -> Result<Self, HostError> {
        let stop = closing.child_token();
        let mut child = program
            .lease_command(state_dir)
            .stdin(Stdio::piped())
            .spawn()
            .map_err(HostError::Spawn)?;
        let pipes = child.stdin.take().zip(child.stdout.take());
        let (exited, ended) = watch::channel(false);
        tokio::spawn(supervise(child, stop.clone(), exited));
        let started = async {
            let (mut stdin, mut stdout) = pipes.ok_or(HostError::NoPipes)?;
            let capacities = tokio::select! {
                () = stop.cancelled() => return Err(HostError::Stopped),
                ready = tokio::time::timeout(program.start_limit(), greet(&mut stdin, &mut stdout)) => {
                    ready.map_err(|_| HostError::NotReady)??
                }
            };
            Ok((HostLink::serve(stdin, stdout, stop.clone()), capacities))
        };
        match started.await {
            Ok((link, capacities)) => Ok(Self {
                link,
                capacities,
                stop,
                ended,
            }),
            Err(error) => {
                stop.cancel();
                gone(ended).await?;
                Err(error)
            }
        }
    }

    pub(crate) fn link(&self) -> &HostLink {
        &self.link
    }

    pub(crate) fn capacities(&self) -> &Capacities {
        &self.capacities
    }

    /// Ends a host that does not do its part. Whoever waits for [`HostProcess::ended`] cleans up its lease.
    pub(crate) fn give_up(&self) {
        self.stop.cancel();
    }

    /// Ends the host and returns once the process is reaped.
    pub(crate) async fn retire(&self) -> Result<(), HostError> {
        self.stop.cancel();
        gone(self.ended.clone()).await
    }

    /// Completes when the process ends, whoever ended it.
    pub(crate) fn ended(&self) -> impl Future<Output = ()> + use<> {
        let mut ended = self.ended.clone();
        async move {
            let _ = ended.wait_for(|ended| *ended).await;
        }
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn gone(mut ended: watch::Receiver<bool>) -> Result<(), HostError> {
    match tokio::time::timeout(GONE_LIMIT, ended.wait_for(|ended| *ended)).await {
        Ok(Ok(_)) => Ok(()),
        _ => Err(HostError::StillRuns),
    }
}

/// Owns the process and reports its end only once it is reaped.
async fn supervise(mut child: Child, stop: CancellationToken, exited: watch::Sender<bool>) {
    let status = tokio::select! {
        status = child.wait() => status,
        () = stop.cancelled() => match tokio::time::timeout(EXIT_GRACE, child.wait()).await {
            Ok(status) => status,
            Err(_) => {
                tracing::warn!("killing a wasmkernel host that outlives its stdin");
                if let Err(error) = child.start_kill() {
                    tracing::error!(%error, "a wasmkernel host cannot be killed");
                }
                child.wait().await
            }
        },
    };
    match status {
        Ok(status) => {
            tracing::debug!(%status, "a wasmkernel host ended");
            exited.send_replace(true);
        }
        Err(error) => tracing::error!(%error, "the end of a wasmkernel host cannot be confirmed"),
    }
}

/// Exchanges versions and waits for the sandbox.
async fn greet(
    stdin: &mut (impl AsyncWrite + Unpin),
    stdout: &mut (impl AsyncRead + Unpin),
) -> Result<Capacities, HostError> {
    let version = ProtocolVersion::CURRENT;
    write_frame(stdin, &Frame::new(WorkerMessage::Hello { version }, Vec::new())?).await?;
    match next(stdout).await? {
        HostMessage::Hello { version } if version.is_current() => {}
        HostMessage::Hello { version } => return Err(HostError::Version { theirs: version }),
        _ => return Err(HostError::OutOfTurn),
    }
    match next(stdout).await? {
        HostMessage::Ready {
            opened: Opened::Fresh,
            capacities,
        } => Ok(capacities),
        _ => Err(HostError::OutOfTurn),
    }
}

async fn next(stdout: &mut (impl AsyncRead + Unpin)) -> Result<HostMessage, HostError> {
    let (message, _) = read_frame(stdout).await?.ok_or(HostError::Gone)?.into_parts();
    match message {
        HostMessage::Error { code, message, .. } => Err(HostError::Failed { code, message }),
        message => Ok(message),
    }
}
