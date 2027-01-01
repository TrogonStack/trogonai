//! The gateway uses its own workload rule. Sessions use their effective egress policy.
//!
//! The policy projection owns the union over the Session subject's own rule
//! and its ancestors. This adapter binds that answer to the exact tenant,
//! Session and Connection, so a policy evaluated for another scope cannot be
//! replayed into this admission.

use trogonai_connections_proto::grants::v1alpha1::connection_grant_terms;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicyRuleKind, policy_subject::Subject};

use super::facts::{AdmissionError, EgressHolder, EgressObservation, EgressPolicyRecord, EgressScope};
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

impl EgressScope {
    pub(super) fn for_query(query: &EgressQuery) -> Result<Self, AdmissionError> {
        let holder = match query.grant.holder.as_ref() {
            Some(connection_grant_terms::Holder::SessionAttempt(holder)) => EgressHolder::Session(
                holder
                    .session_id
                    .as_option()
                    .cloned()
                    .ok_or(AdmissionError::Denied("egress session"))?,
            ),
            Some(connection_grant_terms::Holder::Workload(holder)) => {
                let principal =
                    super::workload::holder_principal(holder, &query.tenant_id, &query.grant.resource_parent)?;
                if query.grant.connection_ref.as_option() != Some(&query.connection_ref)
                    || query.grant.resource_parent != query.connection_ref.resource_parent
                    || query
                        .grant
                        .proxy_binding
                        .as_option()
                        .and_then(|binding| binding.upstream.as_option())
                        != Some(&query.destination)
                {
                    return Err(AdmissionError::Denied("egress workload"));
                }
                EgressHolder::Workload(principal.clone())
            }
            None => return Err(AdmissionError::Denied("egress grant holder")),
        };
        Ok(Self {
            tenant_id: query.tenant_id.clone(),
            holder,
            connection_ref: query.connection_ref.clone(),
        })
    }

    pub(super) fn permits_subject(
        &self,
        rule: &trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleRef,
    ) -> bool {
        match (&self.holder, rule.subject.as_option().and_then(|s| s.subject.as_ref())) {
            (EgressHolder::Workload(principal), Some(Subject::Workload(role))) => *role == principal.role,
            (EgressHolder::Session(_), Some(Subject::AgentId(_) | Subject::Node(_))) => true,
            _ => false,
        }
    }
}

fn observe(query: &EgressQuery, record: EgressPolicyRecord) -> Result<EgressObservation, AdmissionError> {
    let expected = EgressScope::for_query(query)?;
    if record.scope != expected || !expected.permits_subject(&record.policy_ref) {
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
