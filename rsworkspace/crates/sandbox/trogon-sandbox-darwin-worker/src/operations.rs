use crate::{
    assignments::{Assignments, Held},
    terminals::Terminals,
};
use anyhow::{Context, Result, ensure};
use async_nats::Client;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use trogon_sandbox_contract::{
    FileOpRequest, KillCommandRequest, LeaseError, LeaseId, PollCommandRequest, ReadFileRequest, RunCommandRequest,
    TerminalRequest, WriteFilesRequest, WriteStdinRequest,
};
use trogon_sandbox_protocol::{VerifiedRequest, nats_transfer, unsupported_file_op_response};

#[derive(Deserialize)]
struct LeaseRef {
    lease_id: LeaseId,
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Refusal {
    Denied(LeaseError),
}

fn encode(value: &impl Serialize) -> Result<Bytes> {
    Ok(serde_json::to_vec(value)?.into())
}

pub async fn serve(
    client: Client,
    state: Arc<Assignments>,
    terminals: Arc<Terminals>,
    request: VerifiedRequest,
) -> Result<()> {
    let msg = request.message;
    let Some(reply) = msg.reply.clone() else { return Ok(()) };
    let verified = request.scope.context("unsigned Darwin operation")?;
    let Some(held) = state.held(verified.scope()).await else {
        return Ok(());
    };
    let payload = nats_transfer::receive(&client, &msg).await?;
    let scope = verified.scope();
    ensure!(
        verified.matches(msg.subject.as_str(), &payload),
        "request signature does not match the operation body"
    );
    let head: LeaseRef = serde_json::from_slice(&payload)?;
    ensure!(
        head.lease_id == scope.lease_id,
        "operation lease differs from its signed assignment"
    );
    let verb = msg.subject.split('.').nth(3).context("invalid operation subject")?;
    let response = if verb == "checkpoint_running" {
        let checkpoint: trogon_sandbox_contract::CheckpointRunningRequest = serde_json::from_slice(&payload)?;
        capture(&held, &terminals, &checkpoint).await
    } else {
        tokio::select! {
            () = held.stop.cancelled() => Err(anyhow::anyhow!("lease is closing")),
            result = respond(&client, &terminals, &held, verb, &payload, state.supports_file_ops()) => result,
        }
    };
    let body = match response {
        Ok(body) => body,
        Err(error) => {
            tracing::warn!(%error, verb, "Darwin guest operation failed");
            encode(&Refusal::Denied(LeaseError::Backend {
                message: "guest operation failed".into(),
            }))?
        }
    };
    nats_transfer::respond(&client, reply.as_str(), body).await?;
    Ok(())
}

async fn capture(
    held: &Held,
    terminals: &Terminals,
    request: &trogon_sandbox_contract::CheckpointRunningRequest,
) -> Result<Bytes> {
    use trogon_sandbox_contract::{SnapshotExportError, SnapshotExportOutcome};
    let unsupported = |message: &str| {
        SnapshotExportOutcome::Err(SnapshotExportError::Unsupported {
            message: message.to_owned(),
        })
    };
    let Some(name) = request.native_name.as_deref() else {
        return encode(&unsupported("Darwin disk capture requires a native snapshot name"));
    };
    if !held.can_capture {
        return encode(&unsupported("this guest does not support disk capture"));
    }
    let Ok(_operation) = held.operations.try_write() else {
        return encode(&unsupported("a guest operation is in progress"));
    };
    if terminals.active_on(&request.lease_id).await {
        return encode(&unsupported("the guest has an open terminal"));
    }
    let outcome = match held.snapshot(name).await {
        Ok(snapshot) => SnapshotExportOutcome::Native(snapshot),
        Err(error) => SnapshotExportOutcome::Err(SnapshotExportError::Transient {
            message: error.to_string(),
        }),
    };
    encode(&outcome)
}

async fn respond(
    client: &Client,
    terminals: &Arc<Terminals>,
    held: &Held,
    verb: &str,
    payload: &[u8],
    file_ops: bool,
) -> Result<Bytes> {
    let _operation = held.operations.read().await;
    let guest = held.control().await.context("guest is unavailable")?;
    match verb {
        "get_domain" => {
            use trogon_sandbox_contract::{GetSandboxDomainRequest, GetSandboxDomainResponse, Port};
            let request: GetSandboxDomainRequest = serde_json::from_slice(payload)?;
            let result = match &held.application_ports {
                None => GetSandboxDomainResponse::Unsupported,
                Some(ports)
                    if Port::new(request.port).is_ok_and(|port| {
                        !trogon_sandbox_darwin_runtime::reserved_application_port(port) && ports.contains(&port)
                    }) =>
                {
                    GetSandboxDomainResponse::BrokerRouted
                }
                Some(_) => GetSandboxDomainResponse::PortNotExposed,
            };
            encode(&result)
        }
        "preview_http" => {
            use trogon_sandbox_contract::{GuestPreviewRequest, PreviewHttpResult};
            let request: GuestPreviewRequest = serde_json::from_slice(payload)?;
            let result = match &held.application_ports {
                None => PreviewHttpResult::Unsupported,
                Some(ports)
                    if !ports.contains(&request.port)
                        || trogon_sandbox_darwin_runtime::reserved_application_port(request.port) =>
                {
                    PreviewHttpResult::PortNotExposed
                }
                Some(_) => guest.preview(&request).await.unwrap_or(PreviewHttpResult::Unavailable),
            };
            encode(&result)
        }
        "run_command" => {
            let req: RunCommandRequest = serde_json::from_slice(payload)?;
            let result = crate::command::execute(client, &guest, &req, held.stop.clone()).await?;
            encode(&result)
        }
        "poll_command" => encode(
            &guest
                .poll(&serde_json::from_slice::<PollCommandRequest>(payload)?)
                .await?,
        ),
        "kill_command" => encode(
            &guest
                .kill(&serde_json::from_slice::<KillCommandRequest>(payload)?)
                .await?,
        ),
        "write_stdin" => encode(
            &guest
                .write_stdin(&serde_json::from_slice::<WriteStdinRequest>(payload)?)
                .await?,
        ),
        "read_file" => encode(
            &guest
                .read_file(&serde_json::from_slice::<ReadFileRequest>(payload)?)
                .await?,
        ),
        "write_files" => encode(
            &guest
                .write_files(&serde_json::from_slice::<WriteFilesRequest>(payload)?)
                .await?,
        ),
        "terminal" => encode(
            &terminals
                .handle(
                    &guest,
                    &serde_json::from_slice::<TerminalRequest>(payload)?,
                    held.stop.clone(),
                )
                .await?,
        ),
        "file_op" if file_ops => encode(
            &guest
                .file_op(&serde_json::from_slice::<FileOpRequest>(payload)?)
                .await?,
        ),
        "file_op" => encode(&unsupported_file_op_response(
            "darwin_vm",
            &serde_json::from_slice::<FileOpRequest>(payload)?.op,
        )),
        _ => encode(&Refusal::Denied(LeaseError::InvalidSpec {
            reason: format!("unsupported Darwin operation {verb}"),
        })),
    }
}
