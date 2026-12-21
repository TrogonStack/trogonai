use bytes::Bytes;
use trogon_sandbox_contract::{
    LeaseId, SandboxFreezeResponse, SandboxSuspendRequest, SandboxSuspendResponse, SandboxWakeRequest,
    SandboxWakeResponse, SuspendLevel,
};
use trogon_sandbox_protocol::VerbScope;

use super::{Refusal, decode, encode};
use crate::provider::Provider;
use crate::vx::VxError;
use crate::vx::transitions::Transition;

pub(super) async fn handle(
    provider: &Provider,
    lease: &LeaseId,
    scope: &VerbScope,
    verb: &str,
    payload: &[u8],
) -> serde_json::Result<Option<Bytes>> {
    let machine = match provider.machine_for(lease, scope).await {
        Ok(machine) => machine,
        Err(error) => return encode(&Refusal::Denied(error.denial(lease))).map(Some),
    };
    let transition = match verb {
        "pause" => Transition::Pause,
        "resume" => Transition::Resume,
        "suspend" => {
            let request: SandboxSuspendRequest = decode(payload)?;
            if request.level != SuspendLevel::Memory {
                return encode(&SandboxSuspendResponse::Unsupported).map(Some);
            }
            Transition::Hibernate(request.generation)
        }
        _ => {
            let request: SandboxWakeRequest = decode(payload)?;
            if request.level != SuspendLevel::Memory || request.artifact.is_some() {
                return encode(&SandboxWakeResponse::Unsupported).map(Some);
            }
            Transition::Wake(request.generation)
        }
    };
    let response = match provider.transitions.apply(&provider.api, &machine, transition).await {
        Ok(()) => match transition {
            Transition::Pause | Transition::Resume => encode(&SandboxFreezeResponse::Done),
            Transition::Hibernate(_) => encode(&SandboxSuspendResponse::Done {
                artifact: None,
                artifact_bytes: None,
            }),
            Transition::Wake(_) => encode(&SandboxWakeResponse::Done),
        },
        Err(error @ (VxError::Spawn | VxError::Failed(2..=6))) => encode(&Refusal::Denied(
            crate::provider_error::ProviderError::from(error).denial(lease),
        )),
        // A denial would roll back the broker record while the machine may be transitioning.
        Err(_) => return Ok(None),
    };
    response.map(Some)
}
