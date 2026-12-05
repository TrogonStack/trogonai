use async_nats::Client;
use bytes::Bytes;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use trogon_sandbox_contract::{
    FileOpRequest, GetSandboxDomainResponse, LeaseError, LeaseId, ReadFileResponse, RunCommandRequest,
    RunCommandResponse, SandboxFreezeResponse, SandboxSuspendRequest, SandboxSuspendResponse, SandboxWakeRequest,
    SandboxWakeResponse, SnapshotExportError, SnapshotExportOutcome, SuspendLevel, WriteFilesResponse,
};
use trogon_sandbox_protocol::{
    VerbScope, VerifiedRequest, fit_run_command_response, nats_transfer, unsupported_file_op_response,
};

use crate::provider::{Provider, ProviderError};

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
    if matches!(verb, "cancel" | "purge") || !provider.holds(&lease).await {
        return Ok(());
    }

    let response = match (nats_transfer::receive(client, &message).await, scope) {
        (Ok(payload), Some(scope)) if scope.matches(message.subject.as_str(), &payload) => {
            match serde_json::from_slice::<LeaseRef>(&payload) {
                Ok(request) if request.lease_id == lease => {
                    operation(client, provider, &lease, scope.scope(), verb, &payload).await
                }
                _ => encode(&Refusal::Denied(LeaseError::InvalidSpec {
                    reason: "invalid Celesto operation request".to_owned(),
                }))
                .map(Some),
            }
        }
        _ => encode(&Refusal::Denied(LeaseError::Unauthorized {
            reason: "invalid Celesto operation authority".to_owned(),
        }))
        .map(Some),
    };
    let response = match response {
        Ok(Some(response)) => response,
        Ok(None) => return Ok(()),
        Err(_) => encode(&Refusal::Denied(LeaseError::InvalidSpec {
            reason: "invalid Celesto operation request".to_owned(),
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
    match verb {
        "run_command" => {
            let request: RunCommandRequest = decode(payload)?;
            let response = match provider.run(&request, scope).await {
                Ok(output) => {
                    fit_run_command_response(RunCommandResponse::Completed(output), client.server_info().max_payload)
                }
                Err(error) => RunCommandResponse::Denied(error.denial(lease)),
            };
            encode(&response).map(Some)
        }
        "pause" | "resume" => transition_reply(
            provider.set_running(lease, scope, verb == "resume", None).await,
            lease,
            || SandboxFreezeResponse::Done,
            SandboxFreezeResponse::Denied,
        ),
        "suspend" => {
            let request: SandboxSuspendRequest = decode(payload)?;
            if request.level != SuspendLevel::Disk {
                return encode(&SandboxSuspendResponse::Unsupported).map(Some);
            }
            transition_reply(
                provider
                    .set_running(lease, scope, false, Some(request.generation))
                    .await,
                lease,
                || SandboxSuspendResponse::Done {
                    artifact: None,
                    artifact_bytes: None,
                },
                SandboxSuspendResponse::Denied,
            )
        }
        "wake" => {
            let request: SandboxWakeRequest = decode(payload)?;
            if request.level != SuspendLevel::Disk || request.artifact.is_some() {
                return encode(&SandboxWakeResponse::Unsupported).map(Some);
            }
            transition_reply(
                provider.set_running(lease, scope, true, Some(request.generation)).await,
                lease,
                || SandboxWakeResponse::Done,
                SandboxWakeResponse::Denied,
            )
        }
        "get_domain" => encode(&GetSandboxDomainResponse::Unsupported).map(Some),
        "file_op" => {
            let request: FileOpRequest = decode(payload)?;
            encode(&unsupported_file_op_response("celesto", &request.op)).map(Some)
        }
        "read_file" => encode(&ReadFileResponse::Denied(unsupported())).map(Some),
        "write_files" => encode(&WriteFilesResponse::Denied(unsupported())).map(Some),
        "checkpoint_running" | "snapshot" => encode(&SnapshotExportOutcome::Err(SnapshotExportError::Unsupported {
            message: "Celesto snapshots are unavailable".to_owned(),
        }))
        .map(Some),
        _ => encode(&Refusal::Denied(unsupported())).map(Some),
    }
}

fn transition_reply<T: Serialize>(
    result: Result<(), ProviderError>,
    lease: &LeaseId,
    done: impl FnOnce() -> T,
    denied: impl FnOnce(LeaseError) -> T,
) -> serde_json::Result<Option<Bytes>> {
    match result {
        Ok(()) => encode(&done()).map(Some),
        Err(error) if error.is_transition_unconfirmed() => Ok(None),
        Err(error) => encode(&denied(error.denial(lease))).map(Some),
    }
}

fn unsupported() -> LeaseError {
    LeaseError::InvalidSpec {
        reason: "operation unavailable on Celesto".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmed_and_refused_lifecycle_replies_are_not_pending() -> anyhow::Result<()> {
        let lease = LeaseId::new("lease-celesto");
        let confirmed = transition_reply(
            Ok(()),
            &lease,
            || SandboxFreezeResponse::Done,
            SandboxFreezeResponse::Denied,
        )?
        .ok_or_else(|| anyhow::anyhow!("confirmed transition should answer"))?;
        assert_eq!(
            serde_json::from_slice::<SandboxFreezeResponse>(&confirmed)?,
            SandboxFreezeResponse::Done
        );

        let refused = transition_reply(
            Err(ProviderError::Rejected("definitely not accepted")),
            &lease,
            || SandboxFreezeResponse::Done,
            SandboxFreezeResponse::Denied,
        )?
        .ok_or_else(|| anyhow::anyhow!("definite refusal should answer"))?;
        assert!(matches!(
            serde_json::from_slice::<SandboxFreezeResponse>(&refused)?,
            SandboxFreezeResponse::Denied(LeaseError::InvalidSpec { .. })
        ));
        Ok(())
    }

    #[test]
    fn an_accepted_but_unconfirmed_lifecycle_transition_gets_no_reply() -> anyhow::Result<()> {
        let lease = LeaseId::new("lease-celesto");
        let pending = transition_reply(
            Err(ProviderError::TransitionUnconfirmed),
            &lease,
            || SandboxFreezeResponse::Done,
            SandboxFreezeResponse::Denied,
        )?;
        assert!(pending.is_none());
        Ok(())
    }
}
