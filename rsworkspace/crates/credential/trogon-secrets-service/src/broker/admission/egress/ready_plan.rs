use trogon_decider_runtime::StreamRead;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::ReadyPlanIdentity;
use trogon_session_store::{ReadyPlanAuthority, SessionFactCodec, SessionKey, SessionRuntime, wire};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;

use super::{AdmissionError, SessionEgressContext, SessionEgressContextSource, SessionEgressQuery};

/// Joins the Session owner's current Ready plan to live placement and evaluation policy.
pub struct ReadySessionEgressContext<S, A, C, P> {
    sessions: SessionRuntime<S, A, C>,
    placement: P,
    tenant: NodeId,
    namespace: NatsToken,
    reader: SubjectPrincipal,
}

impl<S, A, C, P> ReadySessionEgressContext<S, A, C, P> {
    pub fn new(
        sessions: SessionRuntime<S, A, C>,
        placement: P,
        tenant: NodeId,
        namespace: NatsToken,
        reader: SubjectPrincipal,
    ) -> Self {
        Self {
            sessions,
            placement,
            tenant,
            namespace,
            reader,
        }
    }
}

impl<S, A, C, P> SessionEgressContextSource for ReadySessionEgressContext<S, A, C, P>
where
    S: StreamRead<SessionKey>,
    A: ReadyPlanAuthority<PlanIdentity = ReadyPlanIdentity>,
    C: SessionFactCodec,
    P: SessionEgressContextSource,
{
    async fn context(&self, query: &SessionEgressQuery) -> Result<SessionEgressContext, AdmissionError> {
        if query.tenant_id != self.tenant || query.tenant_id.value.is_empty() {
            return Err(AdmissionError::Denied("egress Session tenant"));
        }
        let key = SessionKey::new(self.namespace.clone(), &query.session_id.value)
            .map_err(|_| AdmissionError::Denied("egress Session key"))?;
        let digest = wire::Digest {
            algorithm: query.plan_digest.algorithm.clone(),
            value: query.plan_digest.value.clone(),
        };
        let (_, plan) = self
            .sessions
            .authorize_ready_attempt(&self.reader, &key, &query.execution_attempt_id, &digest)
            .await
            .map_err(|_| AdmissionError::Unavailable)?
            .ok_or(AdmissionError::Denied("egress Ready attempt"))?;
        verify_identity(query, &plan)?;
        self.placement.context(query).await
    }
}

fn verify_identity(query: &SessionEgressQuery, plan: &ReadyPlanIdentity) -> Result<(), AdmissionError> {
    if query
        .project
        .project_id
        .as_option()
        .map(|project| project.value.as_str())
        != Some(plan.project_id.value.as_str())
    {
        return Err(AdmissionError::Denied("egress plan project"));
    }
    let expected = &query.agent_revision;
    let resolved = &plan.agent_revision;
    let expected_digest = expected
        .configuration
        .as_option()
        .and_then(|configuration| configuration.configuration_digest.as_option());
    let resolved_digest = resolved
        .configuration
        .as_option()
        .and_then(|configuration| configuration.configuration_digest.as_option());
    if expected.agent_id != resolved.agent_id
        || expected.revision_number != resolved.revision_number
        || !matches!((expected_digest, resolved_digest), (Some(expected), Some(resolved))
            if expected.algorithm == resolved.algorithm && expected.value == resolved.value)
    {
        return Err(AdmissionError::Denied("egress plan Agent revision"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
