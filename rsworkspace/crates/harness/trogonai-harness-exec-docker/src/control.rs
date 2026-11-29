use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::Instant;

#[cfg(unix)]
use std::os::unix::process::CommandExt;

use trogonai_harness_host::{CancelToken, Pipeline, ProcessError};

mod constants;

pub(super) use constants::POLL_INTERVAL;
use constants::{CONTROL_LIMIT, CONTROL_TIMEOUT};

pub(super) struct Reply {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub(super) fn docker_command(docker: &Path) -> Command {
    let mut command = Command::new(docker);
    #[cfg(unix)]
    {
        // Canonicalizing a multicall executable must preserve its Docker identity.
        command.arg0("docker");
    }
    command
}

pub(super) fn process(docker: &Path, arguments: &[String]) -> Command {
    let mut command = docker_command(docker);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

pub(super) fn io_error(error: std::io::Error) -> ProcessError {
    if error.kind() == std::io::ErrorKind::NotFound {
        ProcessError::NotFound("docker".into())
    } else {
        ProcessError::SpawnFailed(error.to_string())
    }
}

fn bounded_read(mut source: impl Read) -> std::io::Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 {
            return Ok(result);
        }
        let keep = read.min(CONTROL_LIMIT.saturating_sub(result.len()));
        result.extend_from_slice(&buffer[..keep]);
    }
}

pub(super) fn control(docker: &Path, arguments: &[String]) -> Result<Reply, ProcessError> {
    control_with_input(docker, arguments, None, None)
}

pub(super) fn control_with_input(
    docker: &Path,
    arguments: &[String],
    input: Option<Vec<u8>>,
    cancellation: Option<&Cancellation>,
) -> Result<Reply, ProcessError> {
    if let Some(cancellation) = cancellation {
        cancellation.check()?;
    }
    let mut command = process(docker, arguments);
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().map_err(io_error)?;
    let writer = child.stdin.take().map(|mut stdin| {
        thread::spawn(move || {
            if let Some(input) = input {
                let _ = stdin.write_all(&input);
            }
        })
    });
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let out = thread::spawn(move || bounded_read(stdout));
    let err = thread::spawn(move || bounded_read(stderr));
    let started = Instant::now();
    let ended = loop {
        if cancellation.is_some_and(|cancellation| cancellation.check().is_err()) {
            let _ = child.kill();
            let _ = child.wait();
            break Err(ProcessError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(io_error(error));
            }
            Ok(None) => {}
        }
        if started.elapsed() >= CONTROL_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            break Err(ProcessError::Timeout(CONTROL_TIMEOUT));
        }
        thread::sleep(POLL_INTERVAL);
    };
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let stdout = out
        .join()
        .map_err(|_| ProcessError::SpawnFailed("Docker output reader stopped".into()))?
        .map_err(io_error)?;
    let stderr = err
        .join()
        .map_err(|_| ProcessError::SpawnFailed("Docker error reader stopped".into()))?
        .map_err(io_error)?;
    Ok(Reply {
        status: ended?,
        stdout,
        stderr,
    })
}

pub(super) fn remove(docker: &Path, name: &str) -> Result<(), ProcessError> {
    let reply = control(
        docker,
        &["rm".into(), "--force".into(), "--volumes".into(), name.into()],
    )?;
    if reply.status.success() {
        Ok(())
    } else {
        Err(ProcessError::SpawnFailed(format!(
            "Docker cleanup failed: {}",
            String::from_utf8_lossy(&reply.stderr)
        )))
    }
}

pub(super) struct Cancellation {
    cancel: CancelToken,
    force: CancelToken,
}

impl Cancellation {
    pub(super) fn for_pipeline(pipeline: &Pipeline) -> Self {
        Self {
            cancel: pipeline.cancel.clone(),
            force: pipeline.force.clone(),
        }
    }

    pub(super) fn check(&self) -> Result<(), ProcessError> {
        if self.cancel.is_cancelled() || self.force.is_cancelled() {
            Err(ProcessError::Cancelled)
        } else {
            Ok(())
        }
    }
}
