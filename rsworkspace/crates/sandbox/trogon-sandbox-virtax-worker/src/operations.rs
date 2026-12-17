use async_nats::Client;
use bytes::Bytes;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use trogon_sandbox_contract::{
    FileOpRequest, GetSandboxDomainResponse, LeaseError, LeaseId, ReadFileResponse, RunCommandRequest,
    RunCommandResponse, SandboxFreezeResponse, SandboxSuspendResponse, SandboxWakeResponse, SnapshotExportError,
    SnapshotExportOutcome, WriteFilesResponse,
};
use trogon_sandbox_protocol::{
    VerbScope, VerifiedRequest, fit_run_command_response, nats_transfer, unsupported_file_op_response,
};

use crate::provider::Provider;

#[derive(Deserialize)]
struct LeaseRef {
    lease_id: LeaseId,
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Refusal {
    Denied(LeaseError),
}

pub(crate) async fn handle(client: &Client, provider: &Provider, verified: VerifiedRequest) -> anyhow::Result<()> {
    let VerifiedRequest { message, scope } = verified;
    let Some(reply) = message.reply.as_ref() else {
        return Ok(());
    };
    let mut components = message.subject.split('.');
    let (Some(verb), Some(lease)) = (components.nth(3), components.next()) else {
        return Ok(());
    };
    let lease = LeaseId::new(lease);
    if matches!(verb, "cancel" | "purge") || !provider.holds(&lease).await? {
        return Ok(());
    }

    let response = match (nats_transfer::receive(client, &message).await, scope) {
        (Ok(payload), Some(scope)) if scope.matches(message.subject.as_str(), &payload) => {
            match serde_json::from_slice::<LeaseRef>(&payload) {
                Ok(request) if request.lease_id == lease => {
                    operation(client, provider, &lease, scope.scope(), verb, &payload).await
                }
                _ => encode(&Refusal::Denied(LeaseError::InvalidSpec {
                    reason: "invalid Virtax operation request".to_owned(),
                })),
            }
        }
        _ => encode(&Refusal::Denied(LeaseError::Unauthorized {
            reason: "invalid Virtax operation authority".to_owned(),
        })),
    };
    let response = match response {
        Ok(response) => response,
        Err(_) => encode(&Refusal::Denied(LeaseError::InvalidSpec {
            reason: "invalid Virtax operation request".to_owned(),
        }))?,
    };
    nats_transfer::respond(client, reply.as_str(), response).await?;
    Ok(())
}

fn decode<T: DeserializeOwned>(payload: &[u8]) -> serde_json::Result<T> {
    serde_json::from_slice(payload)
}

fn encode(response: &impl Serialize) -> serde_json::Result<Bytes> {
    serde_json::to_vec(response).map(Bytes::from)
}

async fn operation(
    client: &Client,
    provider: &Provider,
    lease: &LeaseId,
    scope: &VerbScope,
    verb: &str,
    payload: &[u8],
) -> serde_json::Result<Bytes> {
    match verb {
        "run_command" => {
            let request: RunCommandRequest = decode(payload)?;
            let response = match provider.run(&request, scope).await {
                Ok(output) => {
                    fit_run_command_response(RunCommandResponse::Completed(output), client.server_info().max_payload)
                }
                Err(error) => RunCommandResponse::Denied(error.denial(lease)),
            };
            encode(&response)
        }
        "pause" | "resume" => encode(&SandboxFreezeResponse::Unsupported),
        "suspend" => encode(&SandboxSuspendResponse::Unsupported),
        "wake" => encode(&SandboxWakeResponse::Unsupported),
        "get_domain" => encode(&GetSandboxDomainResponse::Unsupported),
        "file_op" => {
            let request: FileOpRequest = decode(payload)?;
            encode(&unsupported_file_op_response("virtax", &request.op))
        }
        "read_file" => encode(&ReadFileResponse::Denied(unsupported())),
        "write_files" => encode(&WriteFilesResponse::Denied(unsupported())),
        "checkpoint_running" | "snapshot" => encode(&SnapshotExportOutcome::Err(SnapshotExportError::Unsupported {
            message: "Virtax snapshots are unavailable".to_owned(),
        })),
        _ => encode(&Refusal::Denied(unsupported())),
    }
}

fn unsupported() -> LeaseError {
    LeaseError::InvalidSpec {
        reason: "operation unavailable on Virtax".to_owned(),
    }
}
