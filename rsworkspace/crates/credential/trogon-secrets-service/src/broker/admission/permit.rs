//! Adapter from a ConnectionPermission history's present state to a permit
//! observation.
//!
//! A cleared policy is withdrawn authority. The complete policy is retained
//! because one history can hold several permits, and any one of them may
//! admit the use.

use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicyRuleKind, PolicyRuleRef};

use super::facts::{AdmissionError, ConnectionPermissionRecord, PermitObservation};
use super::ports::{ConnectionPermissionStateSource, PermitHistory};

/// Reads one ConnectionPermission history through its owning policy service.
#[derive(Clone)]
pub struct ConnectionPermissionHistory<S> {
    source: S,
}

impl<S> ConnectionPermissionHistory<S> {
    pub fn new(source: S) -> Self {
        Self { source }
    }
}

impl<S> PermitHistory for ConnectionPermissionHistory<S>
where
    S: ConnectionPermissionStateSource,
{
    async fn permit(&self, reference: &PolicyRuleRef) -> Result<PermitObservation, AdmissionError> {
        let record = self.source.permission(reference).await?;
        observe(reference, record)
    }
}

fn observe(reference: &PolicyRuleRef, record: ConnectionPermissionRecord) -> Result<PermitObservation, AdmissionError> {
    if reference.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission)
        || record.policy_ref.kind.as_known() != Some(PolicyRuleKind::ConnectionPermission)
        || record.policy_ref.subject != reference.subject
        || reference.stream_revision == 0
        || record.stream_revision < reference.stream_revision
        || record.policy_ref.stream_revision != record.stream_revision
    {
        return Err(AdmissionError::Denied("permit reference"));
    }
    let subject = reference
        .subject
        .as_option()
        .ok_or(AdmissionError::Denied("permit subject"))?;
    let permission = record.permission;
    if permission.subject.as_option() != Some(subject)
        || permission
            .resource_parent
            .as_option()
            .and_then(|parent| parent.subject.as_option())
            != Some(subject)
    {
        return Err(AdmissionError::Denied("permit subject"));
    }
    let policy = permission
        .policy
        .as_option()
        .cloned()
        .ok_or(AdmissionError::Denied("permit cleared"))?;
    if policy.permitted.is_empty() {
        return Err(AdmissionError::Denied("permit cleared"));
    }
    Ok(PermitObservation {
        policy_ref: record.policy_ref,
        policy,
    })
}
