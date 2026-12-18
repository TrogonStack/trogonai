use trogon_connection_audit::attempt::{IdentityProbeAccepted, IdentityProbeAuditError, IdentityProbeAuditWriter};
use trogon_connector_control::authorization_attempts::IdentityError;

use super::ports::{IdentityProbeAudit, IdentityProbeAuditAcceptance, IdentityProbeAuditRequest};

/// Writes a durable onboarding acceptance before the worker resolves staged access.
#[derive(Clone)]
pub struct AttemptIdentityProbeAudit {
    writer: IdentityProbeAuditWriter,
}

impl AttemptIdentityProbeAudit {
    pub fn new(writer: IdentityProbeAuditWriter) -> Self {
        Self { writer }
    }
}

impl IdentityProbeAudit for AttemptIdentityProbeAudit {
    async fn accept(&self, request: &IdentityProbeAuditRequest) -> Result<IdentityProbeAuditAcceptance, IdentityError> {
        let fact = accepted_fact(request)
            .ok_or_else(|| IdentityError::Invalid("incomplete probe audit attribution".into()))?;
        self.writer.append(&fact).await.map_err(|error| match error {
            IdentityProbeAuditError::InvalidFact => IdentityError::Invalid("invalid probe audit attribution".into()),
            other => IdentityError::Unavailable(other.to_string()),
        })?;
        Ok(IdentityProbeAuditAcceptance::acknowledged(
            request.worker_id.clone(),
            request.attempt_ref.clone(),
            request.staged_bundle_ref.clone(),
            request.correlation_id.clone(),
        ))
    }
}

fn accepted_fact(request: &IdentityProbeAuditRequest) -> Option<IdentityProbeAccepted> {
    let release = &request.connector_release;
    let digest = release.definition_digest.as_option()?;
    if digest.algorithm != "sha256" {
        return None;
    }
    Some(IdentityProbeAccepted {
        tenant_id: request.context.tenant.value.clone(),
        project_id: request
            .attempt_ref
            .resource_parent
            .as_option()?
            .project_id
            .as_option()?
            .value
            .clone(),
        attempt_id: request.attempt_ref.attempt_id.as_option()?.value.clone(),
        connection_id: request.context.connection_id.value.clone(),
        initiating_principal: request.context.initiating_principal.value.clone(),
        worker_id: request.worker_id.clone(),
        connector_id: release
            .resource_parent
            .as_option()?
            .connector_id
            .as_option()?
            .value
            .clone(),
        release_id: release.release_id.as_option()?.value.clone(),
        release_definition_sha256: digest.value.as_slice().try_into().ok()?,
        correlation_id: request.correlation_id.value.clone(),
        accepted_at: request.accepted_at,
    })
}
