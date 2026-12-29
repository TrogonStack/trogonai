use std::sync::Arc;

use buffa::MessageName;
use trogon_identity_types::SubjectPrincipal;
use trogon_session_store::{
    AssistantOutcomeAdmission, AssistantOutcomeAuthority, AssistantStartAdmission, AssistantStartAuthority,
    AttemptEndAdmission, AttemptEndAuthority, AttemptReadyAdmission, AttemptStartAdmission, ChildAdmission,
    CreateAdmission, DispatchAdmission, ExecutionAttemptAuthority, ReadyPlanAdmission, ReadyPlanAuthority,
    SessionAdmission, SessionKey, UserMessageAdmission, UserMessageAuthority,
};
use trogonai_proto::session_contracts::trogonai::{
    model_access::provider_connections::v1alpha1::ProviderProtocol, projects::projects::v1alpha1::ProjectId,
};

use super::{PlanAdmission, ReadyPlanIdentity};
use crate::{
    DecodedPlan, PlanAdmissionLease, PlanError, PlanOwnerContext, PlanOwners, PlanSourceLease, RegisteredPlanDecoder,
    shape, source,
    wire::{agent, plan},
};

/// The owner must derive the full selection from authenticated native settings
/// and resolve the exact catalog, driver, connection and credential pins under
/// current policy. Its lease must cover all those authorities. Copying fields
/// from the proposed Session plan cannot establish that independent projection.
pub trait ManagedPlanSourceLease: PlanSourceLease {
    fn primary_model(&self, original: &agent::AgentConfiguration) -> Result<plan::ResolvedModel, PlanError>;
}

/// Immutable inputs for grant issuance. The Session runtime must separately
/// verify the active Ready attempt, and the gateway must recheck live standing.
pub struct ManagedReadyPlanIdentity {
    key: SessionKey,
    identity: ReadyPlanIdentity,
    plan_digest: [u8; 32],
    implementation: agent::AgentImplementation,
    effective_runtime_digest: [u8; 32],
    configuration_digest: [u8; 32],
    primary: plan::ResolvedModel,
    primary_model_name: String,
    selection_digest: [u8; 32],
    route_digest: [u8; 32],
}

impl ManagedReadyPlanIdentity {
    #[cfg(test)]
    pub(crate) fn test_fixture(key: SessionKey, plan_digest: [u8; 32], primary_model_name: impl Into<String>) -> Self {
        Self {
            key,
            identity: ReadyPlanIdentity {
                project_id: ProjectId {
                    value: "project".into(),
                },
                agent_revision: agent::AgentRevisionRef {
                    agent_id: "agent".into(),
                    revision_number: 1,
                    ..Default::default()
                },
            },
            plan_digest,
            implementation: Default::default(),
            effective_runtime_digest: [0; 32],
            configuration_digest: [0; 32],
            primary: Default::default(),
            primary_model_name: primary_model_name.into(),
            selection_digest: [0; 32],
            route_digest: [0; 32],
        }
    }

    pub fn session_key(&self) -> &SessionKey {
        &self.key
    }

    pub fn project_id(&self) -> &ProjectId {
        &self.identity.project_id
    }

    pub fn agent_revision(&self) -> &agent::AgentRevisionRef {
        &self.identity.agent_revision
    }

    pub fn plan_digest(&self) -> &[u8; 32] {
        &self.plan_digest
    }

    pub fn implementation(&self) -> &agent::AgentImplementation {
        &self.implementation
    }

    /// SHA-256 of the interpreter's effective native configuration bytes.
    pub fn effective_runtime_digest(&self) -> &[u8; 32] {
        &self.effective_runtime_digest
    }

    /// SHA-256 of the original AgentConfiguration bytes at the admitted revision.
    pub fn configuration_digest(&self) -> &[u8; 32] {
        &self.configuration_digest
    }

    pub fn primary(&self) -> &plan::ResolvedModel {
        &self.primary
    }

    /// Provider-qualified model for both the recorded generation and host request.
    pub fn primary_model_name(&self) -> &str {
        &self.primary_model_name
    }

    pub fn selection_digest(&self) -> &[u8; 32] {
        &self.selection_digest
    }

    pub fn route_digest(&self) -> &[u8; 32] {
        &self.route_digest
    }
}

/// A separately registered single-model profile for a native extension.
pub struct ManagedPlanAdmission<O> {
    inner: PlanAdmission<O>,
}

impl<O: PlanOwners<PlanLease: ManagedPlanSourceLease>> ManagedPlanAdmission<O> {
    pub fn new(contract: agent::ConfigurationContractRef, owners: Arc<O>) -> Result<Self, PlanError> {
        Ok(Self {
            inner: PlanAdmission::new(RegisteredPlanDecoder::managed(contract)?, owners),
        })
    }

    async fn admit(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        plan: &DecodedPlan,
    ) -> Result<(ManagedReadyPlanIdentity, O::PlanLease), PlanError> {
        let (primary, primary_model_name) = primary_route(plan.value())?;
        let (selection_digest, route_digest) = plan.primary_digests()?;
        if primary.route.model_selection_digest.value.as_slice() != selection_digest {
            return Err(PlanError::DigestMismatch);
        }
        let lease = self
            .inner
            .owners
            .admit_plan(PlanOwnerContext { caller, key, plan })
            .await?;
        let original = source::verify_runtime(&self.inner.decoder, plan, &lease)?;
        let expected = lease.primary_model(&original)?;
        if &expected != primary {
            return Err(PlanError::OriginalSourceMismatch);
        }
        source::live(&lease)?;
        // verify_runtime checked these digests against the source and interpreter bytes.
        let value = plan.value();
        let identity = ManagedReadyPlanIdentity {
            key: key.clone(),
            identity: ReadyPlanIdentity::from_plan(value)?,
            plan_digest: *plan.digest(),
            implementation: original
                .runtime
                .as_option()
                .cloned()
                .ok_or(PlanError::UnsupportedRuntime)?,
            effective_runtime_digest: admitted_digest(&value.effective_runtime_configuration.configuration_digest)?,
            configuration_digest: admitted_digest(&value.effective_configuration.configuration_digest)?,
            primary: expected,
            primary_model_name,
            selection_digest,
            route_digest,
        };
        Ok((identity, lease))
    }
}

fn admitted_digest(digest: &agent::Digest) -> Result<[u8; 32], PlanError> {
    digest
        .value
        .as_slice()
        .try_into()
        .map_err(|_| PlanError::DigestMismatch)
}

impl<O: PlanOwners<PlanLease: ManagedPlanSourceLease>> SessionAdmission for ManagedPlanAdmission<O> {
    type Error = PlanError;
    type Lease = PlanAdmissionLease<O::SourceLease, O::PlanLease>;

    async fn authorize_source(&self, caller: &SubjectPrincipal, key: &SessionKey) -> Result<Self::Lease, PlanError> {
        self.inner.authorize_source(caller, key).await
    }

    async fn authorize_create(&self, material: CreateAdmission<'_>) -> Result<Self::Lease, PlanError> {
        let plan = self.inner.decode_create(&material)?;
        let (_, lease) = self.admit(material.caller, material.key, &plan).await?;
        Ok(PlanAdmissionLease::plan(lease))
    }

    async fn authorize_dispatch(&self, _: DispatchAdmission<'_>) -> Result<Self::Lease, PlanError> {
        Err(PlanError::UnsupportedRuntime)
    }

    async fn authorize_child(&self, _: ChildAdmission<'_>) -> Result<Self::Lease, PlanError> {
        Err(PlanError::UnsupportedRuntime)
    }
}

impl<O: PlanOwners<PlanLease: ManagedPlanSourceLease>> ReadyPlanAuthority for ManagedPlanAdmission<O> {
    type PlanIdentity = ManagedReadyPlanIdentity;

    async fn authorize_ready_plan(
        &self,
        material: ReadyPlanAdmission<'_>,
    ) -> Result<(Self::PlanIdentity, Self::Lease), PlanError> {
        let plan = self.inner.decode_ready(&material)?;
        let (identity, lease) = self.admit(material.caller, material.key, &plan).await?;
        Ok((identity, PlanAdmissionLease::plan(lease)))
    }
}

/// The authenticated user input owner is independent of the generation writer.
pub trait ManagedUserMessageWriter: PlanOwners {
    fn authorize_prompt(
        &self,
        material: UserMessageAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> impl std::future::Future<Output = Result<Self::SourceLease, PlanError>> + Send;
}

impl<O: ManagedUserMessageWriter<PlanLease: ManagedPlanSourceLease>> UserMessageAuthority for ManagedPlanAdmission<O> {
    async fn authorize_user_message(
        &self,
        material: UserMessageAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, PlanError> {
        self.inner
            .owners
            .authorize_prompt(material)
            .await
            .map(PlanAdmissionLease::source)
    }
}

/// Opt-in authority for a trusted writer on the current Ready attempt.
/// The policy lease must cover the caller, attempt and submitted generation.
pub trait ManagedAssistantWriter: PlanOwners {
    fn authorize_generation(
        &self,
        material: AssistantStartAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> impl std::future::Future<Output = Result<Self::SourceLease, PlanError>> + Send;
}

impl<O: ManagedAssistantWriter<PlanLease: ManagedPlanSourceLease>> AssistantStartAuthority for ManagedPlanAdmission<O> {
    async fn authorize_assistant_start(
        &self,
        material: AssistantStartAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, PlanError> {
        if material.command.model != material.identity.primary_model_name() || material.command.settings.is_set() {
            return Err(PlanError::UnsupportedRuntime);
        }
        self.inner
            .owners
            .authorize_generation(material)
            .await
            .map(PlanAdmissionLease::source)
    }
}

/// Verify the authenticated runtime result independently of start permission.
/// A missing or uncertain response does not establish a definitive failure.
pub trait ManagedOutcomeWriter: PlanOwners {
    fn authorize_outcome(
        &self,
        material: AssistantOutcomeAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> impl std::future::Future<Output = Result<Self::SourceLease, PlanError>> + Send;
}

impl<O: ManagedOutcomeWriter<PlanLease: ManagedPlanSourceLease>> AssistantOutcomeAuthority for ManagedPlanAdmission<O> {
    async fn authorize_assistant_outcome(
        &self,
        material: AssistantOutcomeAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, PlanError> {
        if material.start.model != material.identity.primary_model_name() || material.start.settings.is_set() {
            return Err(PlanError::UnsupportedRuntime);
        }
        self.inner
            .owners
            .authorize_outcome(material)
            .await
            .map(PlanAdmissionLease::source)
    }
}

fn primary_route(plan: &plan::SessionExecutionPlan) -> Result<(&plan::ResolvedModel, String), PlanError> {
    let Some(plan::model_access_profile::Profile::Managed(managed)) = plan.model_access.profile.as_ref() else {
        return Err(PlanError::UnsupportedRuntime);
    };
    if !managed.auxiliary.is_empty() || !plan.dependencies.is_empty() {
        return Err(PlanError::UnsupportedRuntime);
    }
    let primary = managed.primary.as_option().ok_or(PlanError::InvalidPlan)?;
    let selection = primary.selection.as_option().ok_or(PlanError::InvalidPlan)?;
    shape::bounded(&selection.version_ref.model_id, 128)?;
    shape::bounded(&selection.version_ref.version, 128)?;
    shape::native(selection.parameters.as_option().ok_or(PlanError::InvalidPlan)?)?;
    let route = primary.route.as_option().ok_or(PlanError::InvalidPlan)?;
    if route.contract_version != Some(1)
        || route.contract.message_type != plan::ResolvedModelRoute::FULL_NAME
        || route.contract.version != "1"
    {
        return Err(PlanError::UnsupportedContract);
    }
    shape::contract(&route.contract)?;
    let provider = match route.protocol.and_then(|value| value.as_known()) {
        Some(ProviderProtocol::OpenaiResponses | ProviderProtocol::OpenaiChatCompletions) => "openai",
        Some(ProviderProtocol::AnthropicMessages) => "anthropic",
        Some(ProviderProtocol::GeminiGenerateContent) => "google-gemini",
        Some(ProviderProtocol::BedrockConverse | ProviderProtocol::BedrockModelInvoke) => "bedrock",
        _ => return Err(PlanError::UnsupportedRuntime),
    };
    if route.provider_subject.is_set() {
        return Err(PlanError::UnsupportedRuntime);
    }
    if route.catalog_pin.version_ref != selection.version_ref
        || route.catalog_pin.definition_digest != selection.definition_digest
    {
        return Err(PlanError::InvalidPlan);
    }
    shape::bounded(&route.provider_model.value, 512)?;
    shape::bounded(&route.connection_id.value, 128)?;
    shape::bounded(&route.credential_binding_id.value, 128)?;
    let driver = route.driver.as_option().ok_or(PlanError::InvalidPlan)?;
    shape::bounded(driver.driver_id.as_deref().ok_or(PlanError::InvalidPlan)?, 128)?;
    shape::bounded(driver.version.as_deref().ok_or(PlanError::InvalidPlan)?, 128)?;
    shape::contract(&driver.translation_contract)?;
    for digest in [
        &selection.definition_digest,
        &route.model_selection_digest,
        &route.connection_configuration_digest,
        &route.credential_configuration_digest,
        &driver.definition_digest,
    ] {
        shape::digest(&digest.algorithm, &digest.value)?;
    }
    Ok((primary, format!("{provider}/{}", route.provider_model.value)))
}

/// Privileged launch policy, independent of plan reads and model requests.
/// Check the caller and the original command against the execution inventory.
/// Ready additionally requires independently verified supervisor evidence
/// for the exact authenticated start. Retain those decisions through append.
pub trait ManagedAttemptWriter: PlanOwners {
    fn authorize_attempt_start(
        &self,
        material: AttemptStartAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> impl std::future::Future<Output = Result<Self::SourceLease, PlanError>> + Send;

    fn authorize_attempt_ready(
        &self,
        material: AttemptReadyAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> impl std::future::Future<Output = Result<Self::SourceLease, PlanError>> + Send;
}

impl<O: ManagedAttemptWriter<PlanLease: ManagedPlanSourceLease>> ExecutionAttemptAuthority for ManagedPlanAdmission<O> {
    async fn authorize_attempt_start(
        &self,
        material: AttemptStartAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, PlanError> {
        self.inner
            .owners
            .authorize_attempt_start(material)
            .await
            .map(PlanAdmissionLease::source)
    }

    async fn authorize_attempt_ready(
        &self,
        material: AttemptReadyAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, PlanError> {
        self.inner
            .owners
            .authorize_attempt_ready(material)
            .await
            .map(PlanAdmissionLease::source)
    }
}

/// A supervisor may retire an observed failed or terminated attempt without
/// receiving permission to start its successor.
pub trait ManagedAttemptEndWriter: PlanOwners {
    fn authorize_attempt_end(
        &self,
        material: AttemptEndAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> impl std::future::Future<Output = Result<Self::SourceLease, PlanError>> + Send;
}

impl<O: ManagedAttemptEndWriter<PlanLease: ManagedPlanSourceLease>> AttemptEndAuthority for ManagedPlanAdmission<O> {
    async fn authorize_attempt_end(
        &self,
        material: AttemptEndAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, PlanError> {
        self.inner
            .owners
            .authorize_attempt_end(material)
            .await
            .map(PlanAdmissionLease::source)
    }
}
