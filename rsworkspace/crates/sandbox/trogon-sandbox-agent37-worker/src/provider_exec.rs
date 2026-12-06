use std::time::Duration;

use base64::Engine;
use trogon_sandbox_contract::{
    CommandExecution, CommandOutput, CommandTimeoutStatus, OutputTruncation, ReadFileRequest, RunCommandRequest,
    StreamedOutput, WriteFilesRequest,
};
use trogon_sandbox_protocol::{
    FileNotFoundError, ReadFileError, cap_buffered, effective_max_output_bytes, resolve_exec_cwd,
};

use crate::check::ensure;
use crate::constants::{
    APPEND, DEFAULT_FILE_MODE, DISCARD, EXEC_GRACE, EXEC_STREAM_LIMIT, FILE_CHUNK, FINISH, MAKE_TEMP, MAX_FILE_BYTES,
    MAX_FILE_MODE, MAX_FILES, MAX_TIMEOUT_SECONDS, READ_TIMEOUT,
};
use crate::{
    Agent37ApiError, Agent37Provider, Agent37ProviderError, CaptureTrailer, ExecOutput, GuestCommand, InstanceId,
};

impl Agent37Provider {
    /// Runs one attached command in the lease's instance and captures its output.
    pub async fn run_command(&self, request: &RunCommandRequest) -> Result<CommandOutput, Agent37ProviderError> {
        let record = self.record(&request.lease_id).await?;
        ensure(
            matches!(request.execution, CommandExecution::Attached)
                && matches!(request.stream_output, StreamedOutput::Disabled)
                && request.run_as_user.is_none(),
            Agent37ProviderError::Rejected("detached, streamed and per-user commands are unavailable on Agent37"),
        )?;
        ensure(
            !request.command.is_empty() && (1..=MAX_TIMEOUT_SECONDS).contains(&request.timeout_seconds),
            Agent37ProviderError::Rejected("a command and a timeout of 1 to 600 seconds are required"),
        )?;
        let mut env = record.env.clone();
        env.extend(request.env.iter().map(|(name, value)| (name.clone(), value.clone())));
        ensure(
            env.keys().all(|name| !name.is_empty() && !name.contains(['=', '\0'])),
            Agent37ProviderError::Rejected("environment variable names must be non-empty without = or NUL"),
        )?;
        let assignments: Vec<String> = env.iter().map(|(name, value)| format!("{name}={value}")).collect();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let cwd = resolve_exec_cwd(&record.cwd, request.cwd.as_deref());
        let command = GuestCommand::capture(&token, request.timeout_seconds, &cwd, &assignments, &request.command)?;
        let timeout = Duration::from_secs(u64::from(request.timeout_seconds)) + EXEC_GRACE;
        let output = self.api.exec(&record.instance, &command, timeout).await?;
        ensure(
            output.exit_code == 0,
            Agent37ProviderError::GuestCaptureFailed(output.exit_code),
        )?;
        let truncated_by_api = output.truncated;
        let trailer = CaptureTrailer::split(output.stderr.into_bytes(), &token)
            .ok_or(Agent37ProviderError::Backend("guest capture did not finish"))?;
        let (status, timed_out) = (trailer.status, trailer.timed_out);
        let cap = effective_max_output_bytes(request.max_output_bytes, EXEC_STREAM_LIMIT);
        let (stdout, out_cut) = cap_buffered(output.stdout.into_bytes(), cap);
        let (stderr, err_cut) = cap_buffered(trailer.into_stderr(), cap);
        let truncated = OutputTruncation::from(truncated_by_api || out_cut.is_truncated() || err_cut.is_truncated());
        Ok(CommandOutput {
            exit_code: if timed_out {
                CommandOutput::TIMED_OUT_EXIT_CODE
            } else {
                status
            },
            stdout,
            stderr,
            timed_out: if timed_out {
                CommandTimeoutStatus::TimedOut
            } else {
                CommandTimeoutStatus::WithinDeadline
            },
            truncated,
        })
    }

    pub(crate) async fn guest_shell(
        &self,
        instance: &InstanceId,
        script: &str,
        args: &[&str],
    ) -> Result<ExecOutput, Agent37ProviderError> {
        let command = GuestCommand::shell(script, args)?;
        let output = self.api.exec(instance, &command, Duration::from_secs(40)).await?;
        ensure(
            output.exit_code == 0,
            Agent37ProviderError::Backend("guest file operation failed"),
        )?;
        Ok(output)
    }

    /// Writes files atomically: each lands in a temporary sibling and is renamed into place.
    pub async fn write_files(&self, request: &WriteFilesRequest) -> Result<(), Agent37ProviderError> {
        let record = self.record(&request.lease_id).await?;
        ensure(
            request.as_user.is_none(),
            Agent37ProviderError::Rejected("per-user file writes are unavailable on Agent37"),
        )?;
        let total: usize = request.files.iter().map(|file| file.content.len()).sum();
        ensure(
            request.files.len() <= MAX_FILES && total <= MAX_FILE_BYTES,
            Agent37ProviderError::Rejected("too many files or too many bytes"),
        )?;
        for file in &request.files {
            ensure(
                !file.path.is_empty() && !file.path.contains('\0'),
                Agent37ProviderError::Rejected("file path is empty or contains NUL"),
            )?;
            ensure(
                file.mode.unwrap_or(DEFAULT_FILE_MODE) <= MAX_FILE_MODE,
                Agent37ProviderError::Rejected("file mode is out of range"),
            )?;
        }
        for file in &request.files {
            let mode = file.mode.unwrap_or(DEFAULT_FILE_MODE);
            let path = resolve_exec_cwd(&record.cwd, Some(&file.path));
            let made = self.guest_shell(&record.instance, MAKE_TEMP, &[&path]).await?;
            let temp = made.stdout.trim();
            let filled = self.fill(&record.instance, temp, &path, &file.content, mode).await;
            if filled.is_err() {
                // Best effort: the temporary file is only litter if this fails too.
                let _ = self.guest_shell(&record.instance, DISCARD, &[temp]).await;
            }
            filled?;
        }
        Ok(())
    }

    async fn fill(
        &self,
        instance: &InstanceId,
        temp: &str,
        path: &str,
        content: &[u8],
        mode: u32,
    ) -> Result<(), Agent37ProviderError> {
        for chunk in content.chunks(FILE_CHUNK) {
            let encoded = base64::engine::general_purpose::STANDARD.encode(chunk);
            self.guest_shell(instance, APPEND, &[temp, &encoded]).await?;
        }
        self.guest_shell(instance, FINISH, &[temp, path, &format!("{mode:o}")])
            .await?;
        Ok(())
    }

    /// Reads a whole file, up to 16 MiB.
    pub async fn read_file(&self, request: &ReadFileRequest) -> Result<Vec<u8>, ReadFileError<Agent37ProviderError>> {
        self.read_all(request).await.map_err(|error| match error {
            Agent37ProviderError::Api(Agent37ApiError::FileNotFound(FileNotFoundError { path })) => {
                ReadFileError::NotFound(FileNotFoundError { path })
            }
            other => ReadFileError::Other(other),
        })
    }

    async fn read_all(&self, request: &ReadFileRequest) -> Result<Vec<u8>, Agent37ProviderError> {
        let record = self.record(&request.lease_id).await?;
        ensure(
            request.as_user.is_none(),
            Agent37ProviderError::Rejected("per-user file reads are unavailable on Agent37"),
        )?;
        let path = resolve_exec_cwd(&record.cwd, Some(&request.path));
        tokio::time::timeout(READ_TIMEOUT, async {
            let mut data = Vec::new();
            loop {
                let (chunk, full) = self.api.read_file_chunk(&record.instance, &path, data.len()).await?;
                data.extend(chunk);
                ensure(
                    data.len() <= MAX_FILE_BYTES,
                    Agent37ProviderError::Rejected("file exceeds the read limit"),
                )?;
                if !full {
                    return Ok(data);
                }
            }
        })
        .await
        .map_err(|_| Agent37ProviderError::TimedOut("file read"))?
    }
}
