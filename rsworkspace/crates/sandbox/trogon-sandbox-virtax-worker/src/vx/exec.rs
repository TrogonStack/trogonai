use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::time::timeout;
use trogon_sandbox_contract::{CommandOutput, CommandTimeoutStatus, OutputTruncation, RunCommandRequest};
use trogon_sandbox_protocol::{
    CappedOutput, DEFAULT_MAX_OUTPUT_BYTES, RedactionSet, StreamRedactor, effective_max_output_bytes, home_dir_for_user,
};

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
    stdout_filter: StreamRedactor,
    stderr_filter: StreamRedactor,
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
                Written::Output(bytes) => {
                    let data = STANDARD.decode(bytes).map_err(|_| VxError::Unconfirmed)?;
                    self.stdout.push(&self.stdout_filter.push(&data));
                }
                Written::Errors(bytes) => {
                    let data = STANDARD.decode(bytes).map_err(|_| VxError::Unconfirmed)?;
                    self.stderr.push(&self.stderr_filter.push(&data));
                }
                Written::Exited(receipt) => exit = Some(receipt),
            }
        }
    }

    fn finish(mut self, exit_code: i32, timed_out: bool) -> CommandOutput {
        self.stdout.push(&self.stdout_filter.finish());
        self.stderr.push(&self.stderr_filter.finish());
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
    #[cfg(all(test, unix))]
    pub(crate) async fn exec(&self, machine: &str, request: &RunCommandRequest) -> Result<CommandOutput, VxError> {
        self.exec_with_defaults(machine, request, None, None).await
    }

    pub(crate) async fn exec_with_defaults(
        &self,
        machine: &str,
        request: &RunCommandRequest,
        user: Option<&str>,
        working_dir: Option<&str>,
    ) -> Result<CommandOutput, VxError> {
        let id = checked_id(machine, "mch_")?;
        let cap = effective_max_output_bytes(request.max_output_bytes, DEFAULT_MAX_OUTPUT_BYTES);
        let filter = RedactionSet::from_request_values(&request.redact_values);
        let mut capture = Capture {
            stdout: CappedOutput::new(cap),
            stderr: CappedOutput::new(cap),
            stdout_filter: filter.stream(),
            stderr_filter: filter.stream(),
        };
        let mut command = self.command();
        command.args([
            "machine",
            "exec",
            id,
            "--json",
            "--no-terminal",
            "--timeout",
            &format!("{}s", request.timeout_seconds),
        ]);
        if let Some(name) = request.run_as_user.as_ref().map(|name| name.as_str()).or(user) {
            command.arg(format!("--user={name}"));
        }
        let home = request.run_as_user.as_ref().map(home_dir_for_user);
        let base = home.as_deref().or(working_dir);
        let cwd = match request.cwd.as_deref() {
            Some(dir) if dir.starts_with('/') => Some(dir.to_owned()),
            Some(dir) => Some(format!("{}/{dir}", base.unwrap_or("/").trim_end_matches('/'))),
            None => base.map(str::to_owned),
        };
        if let Some(cwd) = cwd {
            command.arg(format!("--cwd={cwd}"));
        }
        command.args(request.env.iter().map(|(key, value)| format!("--env={key}={value}")));
        let mut child = command
            .arg("--")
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
