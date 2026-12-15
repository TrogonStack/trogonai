//! Adapter for the effective Session egress evaluation.
//!
//! The policy projection owns the union over the Session subject's own rule
//! and its ancestors. This adapter binds that answer to the exact tenant,
//! Session and Connection, so a policy evaluated for another scope cannot be
//! replayed into this admission.

use trogonai_proto::connections::grants::v1alpha1::connection_grant_terms;
use trogonai_proto::policy::subjects::v1alpha1::PolicyRuleKind;

use super::facts::{AdmissionError, EgressObservation, EgressPolicyRecord, EgressScope};
use super::ports::{EgressPolicyRecordSource, EgressPolicySource, EgressQuery};

#[cfg(feature = "connector-authority")]
mod protected;
#[cfg(feature = "connector-authority")]
mod ready_plan;

#[cfg(feature = "connector-authority")]
pub use protected::{ProtectedSessionEgress, SessionEgressContext, SessionEgressContextSource, SessionEgressQuery};
#[cfg(feature = "connector-authority")]
pub use ready_plan::ReadySessionEgressContext;

/// Reads one effective egress evaluation through its owning projection.
#[derive(Clone)]
pub struct ScopedEgressPolicy<S> {
    source: S,
}

impl<S> ScopedEgressPolicy<S> {
    pub fn new(source: S) -> Self {
        Self { source }
    }
}

impl<S> EgressPolicySource for ScopedEgressPolicy<S>
where
    S: EgressPolicyRecordSource,
{
    async fn effective_egress(&self, query: EgressQuery) -> Result<EgressObservation, AdmissionError> {
        let record = self.source.effective(query.clone()).await?;
        observe(&query, record)
    }
}

fn observe(query: &EgressQuery, record: EgressPolicyRecord) -> Result<EgressObservation, AdmissionError> {
    let expected = EgressScope {
        tenant_id: query.tenant_id.clone(),
        session_id: query
            .grant
            .holder
            .as_ref()
            .and_then(|holder| match holder {
                connection_grant_terms::Holder::SessionAttempt(holder) => Some(holder),
                _ => None,
            })
            .and_then(|holder| holder.session_id.as_option())
            .cloned()
            .ok_or(AdmissionError::Denied("egress session"))?,
        connection_ref: query.connection_ref.clone(),
    };
    if record.scope != expected {
        return Err(AdmissionError::Denied("egress scope"));
    }
    if record.policy_ref.kind.as_known() != Some(PolicyRuleKind::EgressPermission)
        || record.policy_ref.stream_revision == 0
    {
        return Err(AdmissionError::Denied("egress reference"));
    }
    if record.policy.permitted.is_empty() {
        return Err(AdmissionError::Denied("egress cleared"));
    }
    Ok(EgressObservation {
        policy_ref: record.policy_ref,
        policy: record.policy,
        scope: record.scope,
    })
}
