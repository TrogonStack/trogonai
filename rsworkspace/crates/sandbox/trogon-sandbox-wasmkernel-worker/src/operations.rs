use std::sync::Arc;
use std::time::Duration;

use async_nats::{Client, jetstream};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{
    FileOpRequest, KillCommandRequest, LeaseId, PollCommandRequest, ReadFileRequest, RunCommandRequest,
    SnapshotExportError, SnapshotExportOutcome, StopCommandRequest, WriteFilesRequest,
};
use trogon_sandbox_protocol::{
    VerifiedRequest, encode_file_op_response_within, encode_read_file_response_within, fit_poll_command_response,
    fit_run_command_response, nats_transfer,
};

use crate::files::{file_op, read_file, write_files};
use crate::lease::Lease;
use crate::provider::Provider;
use crate::refusal::Refusal;

#[derive(Deserialize)]
struct LeaseRef {
    lease_id: LeaseId,
}

/// Answers one verb for a lease this worker holds. Every worker of the provider gets the request, so one that does not
/// hold the lease, or holds it under another assignment than the request was signed for, stays silent.
pub(crate) async fn handle(
    client: Client,
    jetstream: jetstream::Context,
    provider: Arc<Provider>,
    verified: VerifiedRequest,
) -> anyhow::Result<()> {
    let VerifiedRequest { message, scope } = verified;
    let (Some(reply), Some(scope)) = (message.reply.clone(), scope) else {
        return Ok(());
    };
    let Some(lease) = provider.lease(scope.scope()) else {
        return Ok(());
    };
    let subject = message.subject.as_str();
    let verb = subject.split('.').nth(3).unwrap_or_default();
    // A body with files in it is not even received before its turn.
    let _turn = match verb {
        "read_file" | "write_files" | "file_op" => tokio::select! {
            turn = lease.file_turn() => turn,
            () = lease.closing.cancelled() => return Ok(()),
        },
        _ => None,
    };
    let body = nats_transfer::receive(&client, &message).await?;
    let names_lease =
        serde_json::from_slice::<LeaseRef>(&body).is_ok_and(|head| head.lease_id == scope.scope().lease_id);
    if !names_lease || !scope.matches(subject, &body) {
        anyhow::bail!("a request was signed for another lease or body");
    }
    let max_payload = client.server_info().max_payload;
    let answer = tokio::select! {
        answer = answer(&jetstream, &lease, verb, &body, max_payload) => answer,
        () = lease.closing.cancelled() => encode(&Refusal::invalid("the lease has ended")),
    };
    // The text of a decoding error can quote the request.
    let answer = answer.or_else(|_| encode(&Refusal::invalid(format!("not a valid {verb} request"))))?;
    nats_transfer::respond(&client, reply.as_str(), answer).await?;
    Ok(())
}

async fn answer(
    jetstream: &jetstream::Context,
    lease: &Arc<Lease>,
    verb: &str,
    body: &[u8],
    max_payload: usize,
) -> serde_json::Result<Bytes> {
    match verb {
        "run_command" => {
            let request: RunCommandRequest = serde_json::from_slice(body)?;
            let response = lease.run(&request, jetstream).await;
            encode(&fit_run_command_response(response, max_payload))
        }
        "poll_command" => {
            let request: PollCommandRequest = serde_json::from_slice(body)?;
            encode(&fit_poll_command_response(
                lease.poll_command(&request.execution_id),
                max_payload,
            ))
        }
        "kill_command" => {
            let request: KillCommandRequest = serde_json::from_slice(body)?;
            encode(&lease.kill_command(&request.execution_id, request.signal).await)
        }
        "stop_command" => {
            let request: StopCommandRequest = serde_json::from_slice(body)?;
            let grace = request.grace_seconds.min(StopCommandRequest::MAX_GRACE_SECONDS);
            let grace = Duration::from_secs(grace.into());
            encode(&lease.stop_command(&request.execution_id, grace).await)
        }
        "read_file" => {
            let request: ReadFileRequest = serde_json::from_slice(body)?;
            let response = read_file(lease, &request).await;
            encode_read_file_response_within(&response, &request.path, nats_transfer::MAX_TRANSFER_BYTES)
                .map(Bytes::from)
        }
        "write_files" => {
            let request: WriteFilesRequest = serde_json::from_slice(body)?;
            encode(&write_files(lease, request).await)
        }
        "file_op" => {
            let request: FileOpRequest = serde_json::from_slice(body)?;
            let response = file_op(lease, request).await;
            encode_file_op_response_within(&response, nats_transfer::MAX_TRANSFER_BYTES).map(Bytes::from)
        }
        "snapshot" | "checkpoint_running" => encode(&SnapshotExportOutcome::Err(SnapshotExportError::Unsupported {
            message: "the wasmkernel worker takes no snapshots".to_owned(),
        })),
        "get_domain" | "list_processes" | "native_handle" | "pause" | "resource_usage" | "restart_command"
        | "resume" | "suspend" | "wake" | "write_stdin" => encode(&Refusal::Unsupported),
        _ => encode(&Refusal::invalid(format!(
            "the wasmkernel worker does not serve {verb}"
        ))),
    }
}

fn encode(response: &impl Serialize) -> serde_json::Result<Bytes> {
    serde_json::to_vec(response).map(Bytes::from)
}

#[cfg(test)]
mod tests;
