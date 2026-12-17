use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::time::timeout;
use trogon_sandbox_contract::{CommandOutput, CommandTimeoutStatus, OutputTruncation, RunCommandRequest};
use trogon_sandbox_protocol::{CappedOutput, DEFAULT_MAX_OUTPUT_BYTES, effective_max_output_bytes};

use super::{Vx, VxError, checked_id};

const MAX_FRAME: u64 = 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Written {
    Output(String),
    Errors(String),
    Exited(Exit),
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Exit {
    Code(i32),
    Signal(String),
}

struct Capture {
    stdout: CappedOutput,
    stderr: CappedOutput,
}

impl Capture {
    async fn read(&mut self, stream: impl AsyncRead + Unpin) -> Result<Exit, VxError> {
        let mut reader = BufReader::new(stream);
        let mut line = Vec::new();
        let mut exit = None;
        loop {
            line.clear();
            let len = (&mut reader)
                .take(MAX_FRAME)
                .read_until(b'\n', &mut line)
                .await
                .map_err(|_| VxError::Unconfirmed)?;
            if len == 0 {
                return exit.ok_or(VxError::Unconfirmed);
            }
            if exit.is_some() || len as u64 == MAX_FRAME {
                return Err(VxError::Unconfirmed);
            }
            let frame = serde_json::from_slice(&line).map_err(|_| VxError::Unconfirmed)?;
            match frame {
                Written::Output(bytes) => self
                    .stdout
                    .push(&STANDARD.decode(bytes).map_err(|_| VxError::Unconfirmed)?),
                Written::Errors(bytes) => self
                    .stderr
                    .push(&STANDARD.decode(bytes).map_err(|_| VxError::Unconfirmed)?),
                Written::Exited(receipt) => exit = Some(receipt),
            }
        }
    }

    fn finish(self, exit_code: i32, timed_out: bool) -> CommandOutput {
        let truncated = self.stdout.truncation().is_truncated() || self.stderr.truncation().is_truncated();
        CommandOutput {
            exit_code,
            stdout: self.stdout.into_bytes(),
            stderr: self.stderr.into_bytes(),
            timed_out: CommandTimeoutStatus::from(timed_out),
            truncated: OutputTruncation::from(truncated),
        }
    }
}

impl Vx {
    pub(crate) async fn exec(&self, machine: &str, request: &RunCommandRequest) -> Result<CommandOutput, VxError> {
        let id = checked_id(machine, "mch_")?;
        let cap = effective_max_output_bytes(request.max_output_bytes, DEFAULT_MAX_OUTPUT_BYTES);
        let mut capture = Capture {
            stdout: CappedOutput::new(cap),
            stderr: CappedOutput::new(cap),
        };
        let mut child = self
            .command()
            .args([
                "machine",
                "exec",
                id,
                "--json",
                "--no-terminal",
                "--timeout",
                &format!("{}s", request.timeout_seconds),
                "--",
            ])
            .args(&request.command)
            .spawn()
            .map_err(|_| VxError::Spawn)?;
        let stream = child.stdout.take().ok_or(VxError::Unconfirmed)?;
        // The guest also has a deadline in case the local CLI loses contact.
        let deadline = Duration::from_secs(request.timeout_seconds.into());
        let result = timeout(deadline, async {
            let exit = capture.read(stream).await?;
            let status = child.wait().await.map_err(|_| VxError::Unconfirmed)?;
            let code = status.code().ok_or(VxError::Unconfirmed)?;
            match exit {
                Exit::Code(guest) if guest.rem_euclid(256) == code => Ok(guest),
                Exit::Signal(name) if !name.is_empty() && code >= 128 => Ok(code),
                _ => Err(VxError::Unconfirmed),
            }
        })
        .await;
        match result {
            Ok(code) => Ok(capture.finish(code?, false)),
            Err(_) => {
                let _ = child.kill().await;
                Ok(capture.finish(CommandOutput::TIMED_OUT_EXIT_CODE, true))
            }
        }
    }
}
