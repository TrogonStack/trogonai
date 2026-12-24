use std::sync::Arc;

use trogon_decider_runtime::StreamRead;
use trogon_session_plan::{
    AgentConfigurationArtifactReader, AgentRevisionReader, PlanAdmission, ReadyPlanOwners, ReadyPlanSource,
    RegisteredPlanDecoder, SessionSourceAuthority,
};
use trogon_session_store::{SessionFactCodec, SessionKey, SessionRuntime};

use crate::broker::admission::{ReadySessionEgressContext, SessionEgressContextSource};
use crate::broker::ports::TenantDirectory;

use super::{ConnectorAuthoritiesError, NativeConnectorStartup};

impl NativeConnectorStartup {
    /// Opens the configured verified Agent revision reader with its exact configuration artifact source.
    pub async fn open_agent_revision_reader(&self) -> Result<AgentRevisionReader, ConnectorAuthoritiesError> {
        self.config.ready_session_history()?.open_agent_revisions().await
    }

    /// Opens the configured artifact reader without provisioning or writing Agent history.
    pub async fn open_agent_configuration_artifacts(
        &self,
    ) -> Result<AgentConfigurationArtifactReader, ConnectorAuthoritiesError> {
        self.config.ready_session_history()?.open_artifacts().await
    }

    /// Opens the Broker's protected Session reader with the live owner leases and fact codec supplied by the host.
    pub async fn open_ready_session_context<S, P, C, F>(
        &self,
        decoder: RegisteredPlanDecoder,
        source_owner: Arc<S>,
        plan_owner: Arc<P>,
        codec: C,
        placement: F,
    ) -> Result<
        ReadySessionEgressContext<impl StreamRead<SessionKey> + 'static, PlanAdmission<ReadyPlanOwners<S, P>>, C, F>,
        ConnectorAuthoritiesError,
    >
    where
        S: SessionSourceAuthority,
        P: ReadyPlanSource,
        C: SessionFactCodec,
        F: SessionEgressContextSource,
    {
        let history = self.config.ready_session_history()?;
        let tenant = self
            .tenants
            .tenant_node(&history.tenant)
            .await
            .map_err(|_| ConnectorAuthoritiesError::InvalidReadySessionHistory)?;
        let owners = ReadyPlanOwners::new(history.namespace.clone(), source_owner, plan_owner)?;
        let admission = PlanAdmission::new(decoder, Arc::new(owners));
        let store = history.open().await?;
        let sessions = SessionRuntime::new(Arc::new(store), Arc::new(admission), Arc::new(codec));
        Ok(ReadySessionEgressContext::new(
            sessions,
            placement,
            tenant,
            history.namespace.clone(),
            history.reader.clone(),
        ))
    }
}
