use std::collections::HashSet;
use std::future::Future;

use buffa::MessageField;
use trogon_connector_control::egress_permissions::JetStreamEgressPermissions;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{Digest, ProjectResourceParent};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::{EgressHost, egress_destination};
use trogonai_connections_proto::grants::v1alpha1::connection_grant_terms;
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::{AgentId, AgentRevisionRef};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{PolicyRuleKind, PolicyRuleRef, PolicySubject};
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

use super::{AdmissionError, EgressPolicyRecord, EgressPolicyRecordSource, EgressQuery, EgressScope};

/// An egress check bound to the admitted attempt and its immutable plan.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionEgressQuery {
    pub tenant_id: NodeId,
    pub project: ProjectResourceParent,
    pub session_id: SessionId,
    pub execution_attempt_id: String,
    pub agent_revision: AgentRevisionRef,
    pub plan_digest: Digest,
    pub destination: EgressHost,
}

/// Live placement and destination restriction supplied by the Session authority.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionEgressContext {
    pub query: SessionEgressQuery,
    /// The live hierarchy from the Agent's nearest node through the tenant.
    pub ancestors: Vec<NodeId>,
    /// Whether the destination survives any evaluation isolation restrictions.
    pub destination_allowed: bool,
}

/// Resolves the live scope of the attempt from the Session and hierarchy owners.
pub trait SessionEgressContextSource: Send + Sync {
    fn context(
        &self,
        query: &SessionEgressQuery,
    ) -> impl Future<Output = Result<SessionEgressContext, AdmissionError>> + Send;
}

/// Reads current policy histories for the Agent and its authoritative ancestors.
pub struct ProtectedSessionEgress<S> {
    sessions: S,
    permissions: Box<JetStreamEgressPermissions>,
}

impl<S> ProtectedSessionEgress<S> {
    pub fn new(sessions: S, permissions: impl Into<Box<JetStreamEgressPermissions>>) -> Self {
        Self {
            sessions,
            permissions: permissions.into(),
        }
    }
}

impl<S: SessionEgressContextSource> EgressPolicyRecordSource for ProtectedSessionEgress<S> {
    async fn effective(&self, query: EgressQuery) -> Result<EgressPolicyRecord, AdmissionError> {
        let scope = EgressScope::for_query(&query)?;
        // Only Session attempts have an execution plan or inherit an Agent's policy.
        let (subjects, session_context) = match &scope.holder {
            super::EgressHolder::Workload(principal) => (
                vec![PolicySubject {
                    subject: Some(
                        trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::policy_subject::Subject::Workload(principal.role),
                    ),
                }],
                None,
            ),
            super::EgressHolder::Session(_) => {
                let session = session_query(&query)?;
                let context = self.sessions.context(&session).await?;
                validate_context(&session, &context)?;
                let agent = PolicySubject {
                    subject: AgentId {
                        value: session.agent_revision.agent_id.clone(),
                    }
                    .into(),
                };
                let subjects = std::iter::once(agent)
                    .chain(context.ancestors.iter().cloned().map(|node| PolicySubject {
                        subject: Some(node.into()),
                    }))
                    .collect();
                (subjects, Some(context))
            }
        };
        // The effective set is a union. The receipt identifies the first
        // contributing rule for this exact destination and its live revision.
        for subject in subjects {
            let current = self
                .permissions
                .load(&subject)
                .await
                .map_err(|_| AdmissionError::Unavailable)?;
            let (Some(policy), Some(revision)) = (current.state.policy(), current.revision) else {
                continue;
            };
            if !policy.permitted.iter().any(|destination| {
                matches!(
                    destination.destination.as_ref(),
                    Some(egress_destination::Destination::Host(host)) if host.as_ref() == &query.destination
                )
            }) {
                continue;
            }
            if let Some(context) = &session_context
                && &self.sessions.context(&context.query).await? != context
            {
                return Err(AdmissionError::Stale);
            }
            let confirmed = self
                .permissions
                .load(&subject)
                .await
                .map_err(|_| AdmissionError::Unavailable)?;
            if confirmed.revision != Some(revision) || confirmed.state.policy() != Some(policy) {
                return Err(AdmissionError::Stale);
            }
            return Ok(EgressPolicyRecord {
                scope,
                policy_ref: PolicyRuleRef {
                    subject: MessageField::some(subject),
                    kind: PolicyRuleKind::EgressPermission.into(),
                    stream_revision: revision.as_u64(),
                },
                policy: policy.clone(),
            });
        }
        Err(AdmissionError::Denied("egress destination"))
    }
}

fn session_query(query: &EgressQuery) -> Result<SessionEgressQuery, AdmissionError> {
    let grant = &query.grant;
    let holder = match grant.holder.as_ref() {
        Some(connection_grant_terms::Holder::SessionAttempt(holder)) => holder,
        _ => return Err(AdmissionError::Denied("egress grant holder")),
    };
    if query.tenant_id.value.is_empty()
        || holder.execution_attempt_id.is_empty()
        || grant.connection_ref.as_option() != Some(&query.connection_ref)
    {
        return Err(AdmissionError::Denied("egress grant scope"));
    }
    let project = grant
        .resource_parent
        .as_option()
        .filter(|project| project.project_id.as_option().is_some_and(|id| !id.value.is_empty()))
        .cloned()
        .ok_or(AdmissionError::Denied("egress execution project"))?;
    let session_id = holder
        .session_id
        .as_option()
        .filter(|session| !session.value.is_empty())
        .cloned()
        .ok_or(AdmissionError::Denied("egress session"))?;
    let agent_revision = holder
        .agent_revision_ref
        .as_option()
        .filter(|agent| {
            !agent.agent_id.is_empty()
                && agent.revision_number > 0
                && agent
                    .configuration
                    .as_option()
                    .and_then(|configuration| configuration.configuration_digest.as_option())
                    .is_some_and(|digest| digest.algorithm == "sha256" && digest.value.len() == 32)
        })
        .cloned()
        .ok_or(AdmissionError::Denied("egress agent revision"))?;
    let plan_digest = holder
        .plan_digest
        .as_option()
        .filter(|digest| digest.algorithm == "sha256" && digest.value.len() == 32)
        .cloned()
        .ok_or(AdmissionError::Denied("egress execution plan"))?;
    Ok(SessionEgressQuery {
        tenant_id: query.tenant_id.clone(),
        project,
        session_id,
        execution_attempt_id: holder.execution_attempt_id.clone(),
        agent_revision,
        plan_digest,
        destination: query.destination.clone(),
    })
}

fn validate_context(query: &SessionEgressQuery, context: &SessionEgressContext) -> Result<(), AdmissionError> {
    if &context.query != query {
        return Err(AdmissionError::Denied("egress context scope"));
    }
    let mut ancestors = HashSet::new();
    if context.ancestors.last() != Some(&query.tenant_id)
        || context
            .ancestors
            .iter()
            .any(|node| node.value.is_empty() || !ancestors.insert(node.value.as_str()))
    {
        return Err(AdmissionError::Denied("egress ancestry"));
    }
    if !context.destination_allowed {
        return Err(AdmissionError::Denied("egress evaluation restriction"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
