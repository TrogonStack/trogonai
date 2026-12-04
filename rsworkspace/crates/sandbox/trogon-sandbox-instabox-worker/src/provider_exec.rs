use std::collections::BTreeMap;
use std::time::Duration;

use serde::Serialize;
use trogon_sandbox_contract::{
    CommandExecution, CommandOutput, CommandTimeoutStatus, OutputTruncation, ReadFileRequest, RunCommandRequest,
    StreamedOutput, WriteFilesRequest,
};
use trogon_sandbox_protocol::{
    FileNotFoundError, ReadFileError, cap_buffered, effective_max_output_bytes, resolve_exec_cwd,
};

use crate::check::ensure;
use crate::constants::{
    DEFAULT_FILE_MODE, DEFAULT_TIMEOUT, EXEC_GRACE, EXEC_STREAM_LIMIT, MAX_FILE_BYTES, MAX_FILE_MODE, MAX_FILES,
    MAX_TIMEOUT_SECONDS,
};
use crate::{InstaboxApiError, InstaboxProvider, InstaboxProviderError};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExecRequest<'a> {
    argv: &'a [String],
    envs: &'a BTreeMap<String, String>,
    cwd: &'a str,
    timeout_seconds: u32,
}

impl InstaboxProvider {
    /// Runs one attached command through InstaBox's native argv exec endpoint.
    pub async fn run_command(&self, request: &RunCommandRequest) -> Result<CommandOutput, InstaboxProviderError> {
        let record = self.record(&request.lease_id).await?;
        ensure(
            matches!(request.execution, CommandExecution::Attached)
                && matches!(request.stream_output, StreamedOutput::Disabled)
                && request.run_as_user.is_none(),
            InstaboxProviderError::Rejected("detached, streamed and per-user commands are unavailable on InstaBox"),
        )?;
        ensure(
            !request.command.is_empty() && (1..=MAX_TIMEOUT_SECONDS).contains(&request.timeout_seconds),
            InstaboxProviderError::Rejected("a command and a timeout of 1 to 600 seconds are required"),
        )?;

        let mut env = record.env.clone();
        env.extend(request.env.iter().map(|(name, value)| (name.clone(), value.clone())));
        let cwd = resolve_exec_cwd(&record.cwd, request.cwd.as_deref());
        ensure(
            env.len() <= 256
                && env
                    .iter()
                    .all(|(name, value)| valid_env_name(name) && !value.contains('\0')),
            InstaboxProviderError::Rejected("environment variable names or values are invalid"),
        )?;
        ensure(
            cwd.starts_with('/') && cwd.len() <= 4096 && !cwd.contains('\0'),
            InstaboxProviderError::Rejected("working directory must be absolute, bounded and contain no NUL"),
        )?;
        ensure(
            request.command.iter().all(|argument| !argument.contains('\0')),
            InstaboxProviderError::Rejected("command arguments must not contain NUL"),
        )?;
        let body = ExecRequest {
            argv: &request.command,
            envs: &env,
            cwd: &cwd,
            timeout_seconds: request.timeout_seconds,
        };
        let timeout = Duration::from_secs(u64::from(request.timeout_seconds)) + EXEC_GRACE;
        let output = self.api.exec(&record.machine, &body, timeout).await?;

        let cap = effective_max_output_bytes(request.max_output_bytes, EXEC_STREAM_LIMIT);
        let (stdout, out_cut) = cap_buffered(output.stdout.into_bytes(), cap);
        let (stderr, err_cut) = cap_buffered(output.stderr.into_bytes(), cap);
        let truncated = OutputTruncation::from(output.truncated || out_cut.is_truncated() || err_cut.is_truncated());
        Ok(CommandOutput {
            exit_code: if output.timed_out {
                CommandOutput::TIMED_OUT_EXIT_CODE
            } else {
                output.exit_code
            },
            stdout,
            stderr,
            timed_out: CommandTimeoutStatus::from(output.timed_out),
            truncated,
        })
    }

    /// Writes files through InstaBox's native raw-byte file endpoint.
    pub async fn write_files(&self, request: &WriteFilesRequest) -> Result<(), InstaboxProviderError> {
        let record = self.record(&request.lease_id).await?;
        ensure(
            request.as_user.is_none(),
            InstaboxProviderError::Rejected("per-user file writes are unavailable on InstaBox"),
        )?;
        let total = request
            .files
            .iter()
            .fold(0usize, |total, file| total.saturating_add(file.content.len()));
        ensure(
            request.files.len() <= MAX_FILES && total <= MAX_FILE_BYTES,
            InstaboxProviderError::Rejected("too many files or too many bytes"),
        )?;
        for file in &request.files {
            ensure(
                !file.path.is_empty() && file.path.len() <= 4096 && !file.path.contains('\0'),
                InstaboxProviderError::Rejected("file path is empty, too long or contains NUL"),
            )?;
            ensure(
                file.mode.unwrap_or(DEFAULT_FILE_MODE) <= MAX_FILE_MODE,
                InstaboxProviderError::Rejected("file mode is out of range"),
            )?;
        }

        for file in &request.files {
            let path = resolve_exec_cwd(&record.cwd, Some(&file.path));
            let mode = file.mode.unwrap_or(DEFAULT_FILE_MODE);
            self.api.write_file(&record.machine, &path, mode, &file.content).await?;
        }
        Ok(())
    }

    /// Reads a whole file through InstaBox's native raw-byte file endpoint.
    pub async fn read_file(&self, request: &ReadFileRequest) -> Result<Vec<u8>, ReadFileError<InstaboxProviderError>> {
        self.read_all(request).await.map_err(|error| match error {
            InstaboxProviderError::Api(InstaboxApiError::FileNotFound(FileNotFoundError { path })) => {
                ReadFileError::NotFound(FileNotFoundError { path })
            }
            other => ReadFileError::Other(other),
        })
    }

    async fn read_all(&self, request: &ReadFileRequest) -> Result<Vec<u8>, InstaboxProviderError> {
        let record = self.record(&request.lease_id).await?;
        ensure(
            request.as_user.is_none(),
            InstaboxProviderError::Rejected("per-user file reads are unavailable on InstaBox"),
        )?;
        ensure(
            !request.path.is_empty() && request.path.len() <= 4096 && !request.path.contains('\0'),
            InstaboxProviderError::Rejected("file path is empty, too long or contains NUL"),
        )?;
        let path = resolve_exec_cwd(&record.cwd, Some(&request.path));
        tokio::time::timeout(DEFAULT_TIMEOUT, self.api.read_file(&record.machine, &path))
            .await
            .map_err(|_| InstaboxProviderError::TimedOut("file read"))?
            .map_err(|error| match error {
                InstaboxApiError::ResponseTooLarge { .. } => {
                    InstaboxProviderError::Rejected("file exceeds the read limit")
                }
                other => other.into(),
            })
    }
}

fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_'))
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}
