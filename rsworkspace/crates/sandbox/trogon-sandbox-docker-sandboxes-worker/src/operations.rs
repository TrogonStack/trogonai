use std::sync::Arc;
use std::time::Duration;

use async_nats::Client;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{
    CommandExecution, CommandOutput, CommandTimeoutStatus, FileOpRequest, LeaseAttemptIdentity, LeaseError, LeaseId,
    OutputRetention, OutputTruncation, ReadFileRequest, RunCommandRequest, RunCommandResponse, SnapshotExportError,
    SnapshotExportOutcome, StreamedOutput, WriteFilesRequest, WriteFilesResponse,
};
use trogon_sandbox_protocol::{
    FileNotFoundError, NatsTransferError, ReadFileError, VerifiedRequest, cap_buffered, effective_max_output_bytes,
    fit_run_command_response, nats_transfer, read_file_response, resolve_exec_cwd, unsupported_file_op_response,
};

use crate::api::{ApiError, ExecRequest};
use crate::spec::{valid_env, valid_path};
use crate::{DockerSandboxesProvider, ProviderError, WorkerError};

const MAX_COMMAND_TIMEOUT_SECONDS: u32 = 600;
const MAX_OUTPUT_BYTES: usize = 512 * 1024;
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_FILES: usize = 256;

#[derive(Deserialize)]
struct LeaseRef {
    lease_id: LeaseId,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
enum OperationReply {
    Denied(LeaseError),
}

pub(crate) async fn handle(
    client: Client,
    provider: Arc<DockerSandboxesProvider>,
    verified: VerifiedRequest,
) -> Result<(), WorkerError> {
    let VerifiedRequest { message, scope } = verified;
    let Some(scope) = scope else { return Ok(()) };
    if scope.scope().worker_id.as_ref() != Some(provider.worker_id()) {
        return Ok(());
    }
    let mut subject = message.subject.split('.');
    let verb = subject.nth(3).ok_or(WorkerError::Subject)?;
    let lease = LeaseId::new(subject.next().ok_or(WorkerError::Subject)?);
    if subject.next().is_some() {
        return Err(WorkerError::Subject);
    }
    if matches!(verb, "cancel" | "purge") {
        return Ok(());
    }
    let Some(reply) = &message.reply else { return Ok(()) };
    let answer = async {
        let payload = nats_transfer::receive(&client, &message).await?;
        if !scope.matches(message.subject.as_str(), &payload) {
            return Err(WorkerError::OperationSignature);
        }
        let head: LeaseRef = serde_json::from_slice(&payload)?;
        if head.lease_id != lease || scope.scope().lease_id != lease {
            return Err(WorkerError::LeaseMismatch);
        }
        let identity = provider.assigned_operation(scope.scope()).await?;
        respond(&client, &provider, &identity, verb, &payload).await
    }
    .await;
    let payload = match answer {
        Ok(payload) => payload,
        Err(error) => {
            let denied = match &error {
                WorkerError::OperationSignature | WorkerError::Transfer(NatsTransferError::DispatchAuth(_)) => {
                    LeaseError::Unauthorized {
                        reason: "lease operation failed authentication".to_owned(),
                    }
                }
                WorkerError::Subject | WorkerError::LeaseMismatch | WorkerError::Json(_) => LeaseError::InvalidSpec {
                    reason: "malformed Docker Sandboxes operation".to_owned(),
                },
                WorkerError::Provider(error) => denial(&lease, error),
                _ => LeaseError::Backend {
                    message: "could not receive or serve Docker Sandboxes operation".to_owned(),
                },
            };
            encode(&OperationReply::Denied(denied))?
        }
    };
    nats_transfer::respond(&client, reply.as_str(), payload).await?;
    Ok(())
}

async fn respond(
    client: &Client,
    provider: &DockerSandboxesProvider,
    identity: &LeaseAttemptIdentity,
    verb: &str,
    payload: &[u8],
) -> Result<Bytes, WorkerError> {
    let lease = &identity.lease_id;
    match verb {
        "run_command" => {
            let request: RunCommandRequest = serde_json::from_slice(payload)?;
            let response = match provider.run_command(identity, &request).await {
                Ok(output) => {
                    fit_run_command_response(RunCommandResponse::Completed(output), client.server_info().max_payload)
                }
                Err(error) => RunCommandResponse::Denied(denial(lease, &error)),
            };
            encode(&response)
        }
        "read_file" => {
            let request: ReadFileRequest = serde_json::from_slice(payload)?;
            encode(&read_file_response(
                provider.read_file(identity, &request).await,
                |error| denial(lease, &error),
            ))
        }
        "write_files" => {
            let request: WriteFilesRequest = serde_json::from_slice(payload)?;
            let response = match provider.write_files(identity, request).await {
                Ok(()) => WriteFilesResponse::Written,
                Err(error) => WriteFilesResponse::Denied(denial(lease, &error)),
            };
            encode(&response)
        }
        "file_op" => {
            let request: FileOpRequest = serde_json::from_slice(payload)?;
            encode(&unsupported_file_op_response("docker_sandboxes", &request.op))
        }
        "snapshot" | "checkpoint_running" => encode(&SnapshotExportOutcome::Err(SnapshotExportError::Unsupported {
            message: "snapshots are unavailable on the Docker Sandboxes worker".to_owned(),
        })),
        _ => encode(&OperationReply::Denied(LeaseError::InvalidSpec {
            reason: "operation is unavailable on the Docker Sandboxes worker".to_owned(),
        })),
    }
}

fn encode<T: Serialize>(response: &T) -> Result<Bytes, WorkerError> {
    Ok(Bytes::from(serde_json::to_vec(response)?))
}

fn denial(lease: &LeaseId, error: &ProviderError) -> LeaseError {
    match error {
        ProviderError::OperationScope => LeaseError::Unauthorized {
            reason: error.to_string(),
        },
        ProviderError::Unsupported(_) => LeaseError::InvalidSpec {
            reason: error.to_string(),
        },
        ProviderError::NotRunning | ProviderError::Api(ApiError::NotReady | ApiError::NotFound) => {
            LeaseError::LeaseNotRunning {
                lease_id: lease.clone(),
            }
        }
        _ => LeaseError::Backend {
            message: error.to_string(),
        },
    }
}

impl DockerSandboxesProvider {
    pub async fn run_command(
        &self,
        identity: &LeaseAttemptIdentity,
        request: &RunCommandRequest,
    ) -> Result<CommandOutput, ProviderError> {
        if request.lease_id != identity.lease_id {
            return Err(ProviderError::OperationScope);
        }
        if request.execution != CommandExecution::Attached
            || request.stream_output != StreamedOutput::Disabled
            || request.output_retention != OutputRetention::Buffer
            || request.run_as_user.is_some()
            || request.require_launch_cancellation.is_required()
            || !request.redact_values.is_empty()
        {
            return Err(ProviderError::Unsupported(
                "only attached buffered commands without user overrides, launch cancellation or redaction are available",
            ));
        }
        if request.command.first().is_none_or(String::is_empty)
            || request.command.iter().any(|arg| arg.contains('\0'))
            || !(1..=MAX_COMMAND_TIMEOUT_SECONDS).contains(&request.timeout_seconds)
        {
            return Err(ProviderError::Unsupported(
                "a valid argv and a timeout of 1 to 600 seconds are required",
            ));
        }
        let lease = self.ready_lease(identity).await?;
        let cwd = resolve_exec_cwd(&lease.cwd, request.cwd.as_deref());
        let mut env = lease.env.clone();
        env.extend(request.env.iter().map(|(name, value)| (name.clone(), value.clone())));
        if !valid_path(&cwd) || !valid_env(&env) {
            return Err(ProviderError::Unsupported(
                "command environment or working directory is invalid",
            ));
        }
        let exec = ExecRequest {
            cmd: request.command.clone(),
            env,
            working_dir: Some(cwd),
            user: None,
        };
        let timeout = Duration::from_secs(u64::from(request.timeout_seconds));
        let output = match self.api.exec(&lease.id, &exec, timeout).await {
            Ok(output) => output,
            Err(ApiError::ExecTimeout) => {
                self.retire_command_lease(&lease).await?;
                return Ok(CommandOutput {
                    exit_code: CommandOutput::TIMED_OUT_EXIT_CODE,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    timed_out: CommandTimeoutStatus::from(true),
                    truncated: OutputTruncation::from(false),
                });
            }
            Err(error @ ApiError::ExecUncertain) => {
                self.retire_command_lease(&lease).await?;
                return Err(error.into());
            }
            Err(error) => return Err(error.into()),
        };
        let cap = effective_max_output_bytes(request.max_output_bytes, MAX_OUTPUT_BYTES);
        let (stdout, stdout_cut) = cap_buffered(output.stdout, cap);
        let (stderr, stderr_cut) = cap_buffered(output.stderr, cap);
        Ok(CommandOutput {
            exit_code: output.exit_code,
            stdout,
            stderr,
            timed_out: CommandTimeoutStatus::from(false),
            truncated: OutputTruncation::from(
                output.incomplete || stdout_cut.is_truncated() || stderr_cut.is_truncated(),
            ),
        })
    }

    pub async fn read_file(
        &self,
        identity: &LeaseAttemptIdentity,
        request: &ReadFileRequest,
    ) -> Result<Vec<u8>, ReadFileError<ProviderError>> {
        if request.lease_id != identity.lease_id {
            return Err(ReadFileError::Other(ProviderError::OperationScope));
        }
        if request.as_user.is_some() || !valid_path(&request.path) {
            return Err(ReadFileError::Other(ProviderError::Unsupported(
                "invalid file path or user override",
            )));
        }
        let lease = self.ready_lease(identity).await.map_err(ReadFileError::Other)?;
        let path = resolve_exec_cwd(&lease.cwd, Some(&request.path));
        if !valid_path(&path) {
            return Err(ReadFileError::Other(ProviderError::Unsupported(
                "file path is too long",
            )));
        }
        self.api
            .read_file(&lease.id, &path, MAX_FILE_BYTES)
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|error| match error {
                ApiError::GuestFileNotFound => ReadFileError::NotFound(FileNotFoundError {
                    path: request.path.clone(),
                }),
                error => ReadFileError::Other(error.into()),
            })
    }

    pub async fn write_files(
        &self,
        identity: &LeaseAttemptIdentity,
        request: WriteFilesRequest,
    ) -> Result<(), ProviderError> {
        if request.lease_id != identity.lease_id {
            return Err(ProviderError::OperationScope);
        }
        if request.as_user.is_some()
            || request.files.len() > MAX_FILES
            || request
                .files
                .iter()
                .map(|file| file.content.len())
                .fold(0usize, usize::saturating_add)
                > MAX_FILE_BYTES
        {
            return Err(ProviderError::Unsupported(
                "file count, total bytes or the user override is invalid",
            ));
        }
        let lease = self.ready_lease(identity).await?;
        let files = request
            .files
            .into_iter()
            .map(|file| {
                let path = resolve_exec_cwd(&lease.cwd, Some(&file.path));
                if !valid_path(&file.path) || !valid_path(&path) || file.mode.is_some_and(|mode| mode > 0o777) {
                    return Err(ProviderError::Unsupported("file path or mode is invalid"));
                }
                Ok((path, file.mode, Bytes::from(file.content)))
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (path, mode, content) in files {
            self.api.write_file(&lease.id, &path, mode, content).await?;
        }
        Ok(())
    }
}
