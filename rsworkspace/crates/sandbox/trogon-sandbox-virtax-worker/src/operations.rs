mod files;
mod lifecycle;
pub(crate) use lifecycle::Transitions;

use async_nats::Client;
use bytes::Bytes;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use trogon_sandbox_contract::{
    GetSandboxDomainResponse, LeaseError, LeaseId, NativeHandle, NativeHandleResponse, RunCommandRequest,
    RunCommandResponse, SnapshotExportError, SnapshotExportOutcome,
};
use trogon_sandbox_protocol::{VerbScope, VerifiedRequest, fit_run_command_response, nats_transfer};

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
                }))
                .map(Some),
            }
        }
        _ => encode(&Refusal::Denied(LeaseError::Unauthorized {
            reason: "invalid Virtax operation authority".to_owned(),
        }))
        .map(Some),
    };
    let response = match response {
        Ok(Some(response)) => response,
        Ok(None) => return Ok(()),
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
) -> serde_json::Result<Option<Bytes>> {
    let response = match verb {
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
        "pause" | "resume" | "suspend" | "wake" => {
            return lifecycle::handle(provider, lease, scope, verb, payload).await;
        }
        "native_handle" => encode(&match provider.machine_for(lease, scope).await {
            Ok(vendor_id) => NativeHandleResponse::Available(NativeHandle {
                provider: crate::PROVIDER,
                vendor_id,
                url: None,
                region: None,
            }),
            Err(error) => NativeHandleResponse::Denied(error.denial(lease)),
        }),
        "get_domain" => encode(&GetSandboxDomainResponse::Unsupported),
        "file_op" | "read_file" | "write_files" => files::handle(provider, lease, scope, verb, payload).await,
        "checkpoint_running" | "snapshot" => encode(&SnapshotExportOutcome::Err(SnapshotExportError::Unsupported {
            message: "Virtax snapshots are unavailable".to_owned(),
        })),
        _ => encode(&Refusal::Denied(unsupported())),
    };
    response.map(Some)
}

fn unsupported() -> LeaseError {
    LeaseError::InvalidSpec {
        reason: "operation unavailable on Virtax".to_owned(),
    }
}

#[cfg(all(test, unix))]
fn fake_vx(script: &str) -> anyhow::Result<(tempfile::TempDir, crate::vx::Vx)> {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("vx");
    std::fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}\n"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
    Ok((
        dir,
        crate::vx::Vx::new(path, "https://api.example.com".into(), "fixture".into())?,
    ))
}
