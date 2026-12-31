//! Adapter from an accepted ConnectionAuditFact to invocation evidence.
//!
//! The audit history owns the accepted fact; the durable acknowledgement
//! supplies the correlation id and stream position the fact does not carry.
//! A completed or denied fact is a withdrawal of admission, never evidence.

use trogonai_connection_audit_proto::audit::v1alpha1::connection_audit_fact;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionUseMode;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleKind;

use super::facts::{
    AdmissionError, AuditedInvocation, InvocationAcknowledgement, InvocationEvidence, InvocationFactKind, InvocationUse,
};
use super::ports::{InvocationAuditSource, InvocationEvidenceSource, InvocationQuery};

/// Reads the accepted fact for one invocation and derives its evidence.
#[derive(Clone)]
pub struct ConnectionAuditEvidence<S> {
    source: S,
}

impl<S> ConnectionAuditEvidence<S> {
    pub fn new(source: S) -> Self {
        Self { source }
    }
}

impl<S> InvocationEvidenceSource for ConnectionAuditEvidence<S>
where
    S: InvocationAuditSource,
{
    async fn acknowledgement(&self, query: InvocationQuery) -> Result<InvocationEvidence, AdmissionError> {
        let audited = self.source.accepted(query.clone()).await?;
        observe(query, audited)
    }
}

fn observe(query: InvocationQuery, audited: AuditedInvocation) -> Result<InvocationEvidence, AdmissionError> {
    let AuditedInvocation { acknowledgement, fact } = audited;
    validate_acknowledgement(&acknowledgement, &query)?;
    if fact.tenant.as_option() != Some(&query.tenant_id) || fact.invocation_id.as_option() != Some(&query.invocation_id)
    {
        return Err(AdmissionError::Denied("audit scope"));
    }
    let connection_ref = fact
        .connection_ref
        .as_option()
        .cloned()
        .ok_or(AdmissionError::Denied("audit connection"))?;
    if connection_ref.connection_id.as_option().is_none()
        || connection_ref.configuration_digest.as_option().is_none()
        || connection_ref.connector_release_ref.as_option().is_none()
    {
        return Err(AdmissionError::Denied("audit connection"));
    }
    let authorized_use = match fact.authorization.as_ref() {
        Some(connection_audit_fact::Authorization::Granted(granted)) => {
            InvocationUse::Session(granted.as_ref().clone())
        }
        Some(connection_audit_fact::Authorization::ModelInference(workload)) => {
            let principal = super::workload::principal(workload, &query.tenant_id)?;
            if fact
                .principal
                .as_option()
                .is_none_or(|id| id.value != principal.spiffe_id)
                || fact.mode != Some(ConnectionUseMode::HttpProxy.into())
                || fact.mcp_tool.is_set()
            {
                return Err(AdmissionError::Denied("audit workload"));
            }
            InvocationUse::Workload(workload.as_ref().clone())
        }
        _ => return Err(AdmissionError::Denied("audit authorization")),
    };
    if authorized_use.grant_ref() != Some(&query.grant_ref) {
        return Err(AdmissionError::Denied("audit grant"));
    }
    if !matches!(fact.fact.as_ref(), Some(connection_audit_fact::Fact::Accepted(_))) {
        return Err(AdmissionError::Denied("invocation not accepted"));
    }
    let mode = fact
        .mode
        .as_ref()
        .and_then(|mode| mode.as_known())
        .ok_or(AdmissionError::Denied("audit mode"))?;
    if !matches!(mode, ConnectionUseMode::HttpProxy | ConnectionUseMode::McpSession) {
        return Err(AdmissionError::Denied("audit mode"));
    }
    let authorization_generation = fact.authorization_generation.unwrap_or(0);
    if authorization_generation == 0 {
        return Err(AdmissionError::Denied("audit generation"));
    }
    let permit_ref = fact
        .permit_ref
        .as_option()
        .cloned()
        .ok_or(AdmissionError::Denied("audit permit"))?;
    if permit_ref.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission) || permit_ref.stream_revision == 0 {
        return Err(AdmissionError::Denied("audit permit"));
    }
    let proxy_binding_id = match mode {
        ConnectionUseMode::HttpProxy => Some(
            fact.proxy_binding_id
                .as_option()
                .cloned()
                .ok_or(AdmissionError::Denied("audit binding"))?,
        ),
        ConnectionUseMode::McpSession => {
            if fact.proxy_binding_id.as_option().is_some() {
                return Err(AdmissionError::Denied("audit binding"));
            }
            None
        }
        _ => return Err(AdmissionError::Denied("audit mode")),
    };
    let mcp_binding_id = match mode {
        ConnectionUseMode::McpSession => Some(
            fact.mcp_binding_id
                .as_option()
                .filter(|id| !id.value.is_empty())
                .cloned()
                .ok_or(AdmissionError::Denied("audit binding"))?,
        ),
        _ if fact.mcp_binding_id.is_set() => return Err(AdmissionError::Denied("audit binding")),
        _ => None,
    };
    if let Some(delegation) = fact.delegation.as_option()
        && (delegation.owner.as_option().is_none() || delegation.delegating_permit_ref.as_option() != Some(&permit_ref))
    {
        return Err(AdmissionError::Denied("audit delegation"));
    }
    let accepted_at = fact
        .occurred_at
        .as_option()
        .and_then(super::timestamp_to_system)
        .ok_or(AdmissionError::Denied("audit time"))?;
    Ok(InvocationEvidence {
        kind: InvocationFactKind::Accepted,
        acknowledgement,
        tenant_id: query.tenant_id,
        invocation_id: query.invocation_id,
        correlation_id: query.correlation_id,
        accepted_at,
        authorized_use,
        connection_ref,
        mode,
        authorization_generation,
        permit_ref,
        delegation: fact.delegation.as_option().cloned(),
        proxy_binding_id,
        mcp_binding_id,
    })
}

fn validate_acknowledgement(
    acknowledgement: &InvocationAcknowledgement,
    query: &InvocationQuery,
) -> Result<(), AdmissionError> {
    if acknowledgement.event_id.is_empty()
        || acknowledgement.stream.is_empty()
        || acknowledgement.sequence == 0
        || acknowledgement.invocation_id != query.invocation_id
        || acknowledgement.correlation_id != query.correlation_id
    {
        return Err(AdmissionError::Denied("acknowledgement"));
    }
    Ok(())
}
