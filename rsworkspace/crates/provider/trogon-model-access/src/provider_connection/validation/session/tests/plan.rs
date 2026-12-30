mod registry_tests;

use std::{sync::Arc, time::Instant};

use async_nats::jetstream::Context;
use buffa::{Message, MessageName};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use trogon_decider_runtime::CommandId;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::{
    AgentConfigurationArtifactReader, AgentConfigurationArtifactStoreConfig, AgentConfigurationArtifactWriter,
    AgentProvisionCommand, AgentRevisionAuthorityLease, AgentRevisionHistoryConfig, AgentRevisionPlanSource,
    AgentRevisionReader, AgentRevisionWriter, DelegationOwnerContext, ManagedAssistantWriter, ManagedOutcomeWriter,
    ManagedPrimaryResolver, ManagedReadyPlanIdentity, ManagedUserMessageWriter, ManagedVerifiedPlanSourceLease,
    ModelSelectionRuntime, PlanError, PlanOwnerContext, PlanOwners, RegisteredPlanDecoder, RegistryReadyPlan,
    RegistryReadyPlanInventory, VerifiedPlanSourceLease, provision_agent_configuration_artifact_stream,
    provision_agent_revision_history_stream,
    wire::{agent, plan},
};
use trogon_session_store::{SessionAdmissionLease, SessionKey, wire};
use uuid::Uuid;

use super::super::{ApprovalLease, ProviderProtocol};

pub(super) const ATTEMPT_ID: &str = "attempt";
pub(super) const REMOTE_SUBJECT: &str = "supervisor";
const HOST_STORAGE: &str = "fixture-host";
pub(super) const HOST_BYTES: &[u8] = b"host";

/// Shared protected registry used by managed Sessions and Team roster fixtures.
pub(super) const REGISTRY_STREAM: &str = "TEAM_AGENT_REGISTRY";
pub(super) const REGISTRY_SUBJECT_PREFIX: &str = "fixture.team.registry";
pub(super) const ARTIFACT_STREAM: &str = "TEAM_AGENT_CONFIG";
pub(super) const ARTIFACT_SUBJECT_PREFIX: &str = "fixture.team.configurations";

pub(super) fn launch_owner() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("service", "supervisor").unwrap()
}

/// Distinct Session outcome writer. Separate from the person reader and executor.
pub(super) fn outcome_writer() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("service", "quinn").unwrap()
}

pub(super) fn host_artifact_ref() -> wire::ClaimCheck {
    wire::ClaimCheck {
        storage_ref: wire::StorageLocator {
            value: HOST_STORAGE.into(),
        }
        .into(),
        digest: wire::Digest {
            algorithm: "sha256".into(),
            value: Sha256::digest(HOST_BYTES).to_vec(),
        }
        .into(),
    }
}

fn digest(bytes: &[u8]) -> agent::Digest {
    agent::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(bytes).to_vec(),
    }
}

fn contract(name: &str) -> agent::ConfigurationContractRef {
    agent::ConfigurationContractRef {
        message_type: name.into(),
        version: "1".into(),
        definition_digest: digest(name.as_bytes()).into(),
    }
}

fn native(name: &str, bytes: Vec<u8>) -> agent::NativeConfiguration {
    agent::NativeConfiguration {
        contract: contract(name).into(),
        configuration_digest: digest(&bytes).into(),
        configuration_bytes: bytes,
    }
}

fn named_driver(name: &str) -> plan::ModelDriverRef {
    plan::ModelDriverRef {
        driver_id: Some(name.into()),
        version: Some("1".into()),
        definition_digest: digest(name.as_bytes()).into(),
        translation_contract: contract("fixture.Translation").into(),
    }
}

/// The driver for a personal route, whose model family selects the protocol.
pub(super) fn driver(model: &str) -> plan::ModelDriverRef {
    named_driver(if model.starts_with("claude-") {
        "messages"
    } else {
        "responses"
    })
}

/// A model ID alone does not name the API, so the route's protocol does.
pub(super) fn driver_name(protocol: ProviderProtocol) -> &'static str {
    match protocol {
        ProviderProtocol::OpenaiResponses => "responses",
        ProviderProtocol::OpenaiChatCompletions => "chat-completions",
        ProviderProtocol::AnthropicMessages => "messages",
        ProviderProtocol::GeminiGenerateContent => "generate-content",
        ProviderProtocol::BedrockConverse => "converse",
        ProviderProtocol::BedrockModelInvoke => "invoke-model",
        other => panic!("no reviewed driver for {other:?}"),
    }
}

pub(super) fn route_driver(route: &plan::ResolvedModelRoute) -> plan::ModelDriverRef {
    named_driver(driver_name(route.protocol.and_then(|value| value.as_known()).unwrap()))
}

fn public_identity_key() -> agent::Ed25519PublicJwk {
    agent::Ed25519PublicJwk {
        x: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
    }
}

pub(super) fn registry_config() -> AgentRevisionHistoryConfig {
    AgentRevisionHistoryConfig::new(REGISTRY_STREAM, REGISTRY_SUBJECT_PREFIX, 1).unwrap()
}

pub(super) fn artifact_config() -> AgentConfigurationArtifactStoreConfig {
    AgentConfigurationArtifactStoreConfig::new(ARTIFACT_STREAM, ARTIFACT_SUBJECT_PREFIX, 1).unwrap()
}

/// Only the matching Session may complete a dynamic model turn.
pub(super) type ExpectedTurn = Arc<std::sync::OnceLock<(uuid::Uuid, String)>>;

/// Builds the managed plan and provisions its original Agent revision before Session Start.
pub(super) async fn managed_named(
    js: &Context,
    project: &str,
    mut route: plan::ResolvedModelRoute,
    session_id: &str,
    agent_id: &str,
    expected_turn: ExpectedTurn,
    model_policy: tokio::sync::watch::Receiver<bool>,
) -> (Arc<Owners>, wire::CreateSession, plan::SessionExecutionPlan, Vec<u8>) {
    let selection = agent::ModelSelection {
        version_ref: route.catalog_pin.version_ref.clone(),
        definition_digest: route.catalog_pin.definition_digest.clone(),
        parameters: native("google.protobuf.Empty", vec![]).into(),
    };
    let settings = native(agent::ModelSelection::FULL_NAME, selection.encode_to_vec());
    route.contract_version = Some(1);
    route.contract = contract(plan::ResolvedModelRoute::FULL_NAME).into();
    route.model_selection_digest = settings.configuration_digest.clone();
    route.driver = route_driver(&route).into();

    let implementation: agent::AgentImplementation = serde_json::from_value(json!({
        "registeredExtension":{"extensionId":"runtime","version":"1"},
        "definitionDigest":digest(b"runtime")
    }))
    .unwrap();
    let mut source = agent::AgentConfiguration {
        runtime: implementation.clone().into(),
        contract_version: 1,
        description: "Managed provider fixture".into(),
        ..Default::default()
    };
    let any = source.settings.get_or_insert_default();
    any.type_url = agent::ModelSelection::TYPE_URL.into();
    any.value = settings.configuration_bytes.clone().into();
    // Only the named reviewer advertises a skill so other fixtures keep an empty offer.
    if agent_id == "review-agent" {
        source.interface = agent::AgentInterface {
            offered_skills: vec![agent::OfferedSkill {
                skill_key: "verify".into(),
                display_name: "Verify".into(),
                description: "Verify a review".into(),
                ..Default::default()
            }],
            default_input_media_types: vec!["text/plain".into()],
            default_output_media_types: vec!["text/plain".into()],
            interaction: agent::InteractionCapabilities::default().into(),
        }
        .into();
    }
    let original = source.encode_to_vec();
    let configuration = agent::AgentConfigurationRef {
        configuration_digest: digest(&original).into(),
    };
    let revision = agent::AgentRevisionRef {
        agent_id: agent_id.into(),
        revision_number: 1,
        configuration: configuration.clone().into(),
    };
    let directory: plan::WorkingDirectory = serde_json::from_value(json!({
        "checkout":{"checkoutId":"checkout","uri":"git+ssh://example.test/project","revision":"revision"},
        "relativePath":"", "filesystemContract":contract("fixture.Filesystem")
    }))
    .unwrap();
    let contract_ref = RegisteredPlanDecoder::managed_primary_contract();
    let plan: plan::SessionExecutionPlan = serde_json::from_value(json!({
        "contractVersion":1, "contract":contract_ref, "sessionId":session_id, "projectId":{"value":project},
        "agentRevision":revision, "effectiveConfiguration":configuration, "implementation":implementation,
        "runtimeSettings":settings, "effectiveRuntimeConfiguration":settings,
        "variables":{"values":{}}, "modelAccess":{"managed":{"primary":{"selection":selection,"route":route}}},
        "compaction":{"noPlatformCompaction":{}}, "executionContract":settings.contract.as_option().unwrap(),
        "workingDirectory":directory
    }))
    .unwrap();
    let plan_bytes = plan.encode_to_vec();
    let plan_digest: [u8; 32] = Sha256::digest(&plan_bytes).into();
    let command = wire::CreateSession {
        session_id: session_id.into(),
        checkout_ref: plan.working_directory.checkout.clone(),
        execution_plan: wire::StoredSessionExecutionPlan {
            plan_digest: wire::Digest {
                algorithm: "sha256".into(),
                value: plan_digest.to_vec(),
            }
            .into(),
            plan_bytes,
        }
        .into(),
        candidate_ref: Default::default(),
    };
    let interpreter = ModelSelectionRuntime::new(
        implementation,
        contract(agent::ModelSelection::FULL_NAME),
        contract("google.protobuf.Empty"),
        directory,
    )
    .unwrap();
    let deadline = Instant::now() + super::AUTHORITY_LIFETIME;
    let retained = Box::pin(provision_and_admit(
        js,
        project,
        &revision,
        &original,
        interpreter.clone(),
        deadline,
    ))
    .await;
    let owners = Owners {
        expected_turn,
        inventory: Arc::new(Inventory {
            model_policy,
            interpreter,
            resolver: ManagedPrimaryResolver::new(project, revision, route).unwrap(),
            key: SessionKey::new(NatsToken::new("workspace").unwrap(), session_id).unwrap(),
            plan_digest,
            deadline,
        }),
        retained: Arc::new(retained),
    };
    (Arc::new(owners), command, plan, original)
}

/// Provisions the original artifact and Agent revision, then retains one plan-source lease.
async fn provision_and_admit(
    js: &Context,
    project: &str,
    revision: &agent::AgentRevisionRef,
    original: &[u8],
    interpreter: ModelSelectionRuntime,
    deadline: Instant,
) -> VerifiedPlanSourceLease<AgentRevisionAuthorityLease, ModelSelectionRuntime> {
    let registry = registry_config();
    let artifacts = artifact_config();
    provision_agent_revision_history_stream(js, &registry).await.unwrap();
    provision_agent_configuration_artifact_stream(js, &artifacts)
        .await
        .unwrap();
    let artifact_writer = AgentConfigurationArtifactWriter::open(js.clone(), artifacts.clone())
        .await
        .unwrap();
    let configuration = revision.configuration.as_option().unwrap().clone();
    artifact_writer
        .store_once(&agent::StoredAgentConfiguration {
            configuration_digest: configuration.configuration_digest.clone(),
            configuration_bytes: original.to_vec(),
        })
        .await
        .unwrap();
    let artifact_reader = AgentConfigurationArtifactReader::open(js, artifacts).await.unwrap();
    let writer = AgentRevisionWriter::open(js.clone(), registry.clone(), artifact_reader.clone())
        .await
        .unwrap();
    let provisioned = writer
        .provision(AgentProvisionCommand {
            command_id: CommandId::new(Uuid::new_v4()),
            agent_id: revision.agent_id.clone(),
            display_name: format!("managed fixture {}", revision.agent_id),
            parent: project.into(),
            configuration,
            public_identity_key: public_identity_key(),
            provisioning_id: None,
            fork_origin: None,
        })
        .await
        .unwrap();
    assert_eq!(provisioned.revision().reference(), revision);
    let reader = AgentRevisionReader::open(js.clone(), registry)
        .await
        .unwrap()
        .with_artifact_reader(artifact_reader);
    let plan_source = AgentRevisionPlanSource::new(reader, interpreter);
    let retained = plan_source.admit(project, revision.clone(), deadline).await.unwrap();
    retained.require_live().unwrap();
    retained
}

// Keep the approved provider route and retained registry authority outside the submitted plan.
#[derive(Clone)]
pub(super) struct Owners {
    expected_turn: ExpectedTurn,
    pub(super) inventory: Arc<Inventory>,
    retained: Arc<VerifiedPlanSourceLease<AgentRevisionAuthorityLease, ModelSelectionRuntime>>,
}

pub(super) struct Inventory {
    model_policy: tokio::sync::watch::Receiver<bool>,
    interpreter: ModelSelectionRuntime,
    pub(super) resolver: ManagedPrimaryResolver,
    key: SessionKey,
    pub(super) plan_digest: [u8; 32],
    deadline: Instant,
}

impl PlanOwners for Owners {
    type SourceLease = Self;
    type PlanLease = ManagedVerifiedPlanSourceLease<AgentRevisionAuthorityLease, ModelSelectionRuntime, ApprovalLease>;

    async fn authorize_source(&self, caller: &SubjectPrincipal, key: &SessionKey) -> Result<Self, PlanError> {
        let reader = SubjectPrincipal::from_tokens("person", "fixture").unwrap();
        if (caller != &reader && caller != &launch_owner() && caller != &self.inventory.outcome_writer())
            || key != &self.inventory.key
        {
            return Err(PlanError::SourceUnavailable);
        }
        self.require_live()?;
        Ok(self.clone())
    }

    async fn admit_plan(&self, context: PlanOwnerContext<'_>) -> Result<Self::PlanLease, PlanError> {
        self.authorize_source(context.caller, context.key).await?;
        self.retained.require_live()?;
        let policy = ApprovalLease::acquire(&self.inventory.model_policy, self.inventory.deadline);
        ManagedVerifiedPlanSourceLease::new(self.retained.as_ref().clone(), policy, &self.inventory.resolver)
    }

    async fn authorize_delegation(&self, _: DelegationOwnerContext<'_>) -> Result<Self, PlanError> {
        Err(PlanError::UnsupportedRuntime)
    }
}

impl ManagedOutcomeWriter for Owners {
    async fn authorize_outcome(
        &self,
        material: trogon_session_store::AssistantOutcomeAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> Result<Self, PlanError> {
        if material.caller == &launch_owner() || material.attempt.started.execution_attempt_id != ATTEMPT_ID {
            return Err(PlanError::SourceUnavailable);
        }
        match material.command {
            trogon_session_store::AssistantOutcomeCommand::Complete(bytes) => {
                let result = wire::CompleteAssistantMessage::decode_from_slice(bytes).unwrap();
                assert_eq!(result.message.usage.input_tokens, Some(3));
                assert!(!result.message.usage.cost.is_set());
                let messages_model =
                    super::provider_wire::ProviderWire(super::Endpoint::AnthropicMessages).model_name();
                if result.message.model.as_deref() == Some(messages_model.as_str()) {
                    assert_eq!(result.message.usage.cache_creation_tokens, Some(1));
                    assert_eq!(result.message.usage.cache_read_tokens, Some(1));
                }
                let (expected, tokens) = match material.start.turn_id.as_str() {
                    "complete" => (format!("hi{}", "x".repeat(64 * 1024 - 2)), 4096),
                    "host" | "recover" | "restart" => ("hi".to_owned(), 1),
                    id if uuid::Uuid::parse_str(id).is_ok() => match self.expected_turn.get() {
                        Some((turn, text)) => {
                            assert_eq!(id, turn.to_string());
                            (text.clone(), 1)
                        }
                        None => ("hi".to_owned(), 1),
                    },
                    _ => panic!("unexpected completion"),
                };
                assert_eq!(result.message.usage.output_tokens, Some(tokens));
                assert!(
                    matches!(&result.message.content[0].kind, Some(wire::content_block::Kind::Text(text)) if text == &expected)
                );
            }
            trogon_session_store::AssistantOutcomeCommand::Fail(_) => assert_eq!(material.start.turn_id, "cancelled"),
        }
        self.authorize_source(material.caller, material.key).await
    }
}

impl ManagedUserMessageWriter for Owners {
    async fn authorize_prompt(
        &self,
        material: trogon_session_store::UserMessageAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> Result<Self, PlanError> {
        if material.caller == &launch_owner()
            || material.attempt.started.execution_attempt_id != ATTEMPT_ID
            || material.command.turn_id == "no-input"
        {
            return Err(PlanError::SourceUnavailable);
        }
        self.authorize_source(material.caller, material.key).await
    }
}

impl ManagedAssistantWriter for Owners {
    async fn authorize_generation(
        &self,
        material: trogon_session_store::AssistantStartAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> Result<Self, PlanError> {
        if material.caller == &launch_owner()
            || material.attempt.started.execution_attempt_id != ATTEMPT_ID
            || material.command.turn_id == "denied"
        {
            return Err(PlanError::SourceUnavailable);
        }
        self.authorize_source(material.caller, material.key).await
    }
}

impl SessionAdmissionLease for Owners {
    type Error = PlanError;

    fn require_live(&self) -> Result<(), PlanError> {
        self.retained.require_live()?;
        (Instant::now() < self.inventory.deadline)
            .then_some(())
            .ok_or(PlanError::AuthorityWithdrawn)
    }

    fn deadline(&self) -> Instant {
        self.inventory.deadline.min(self.retained.deadline())
    }

    async fn withdrawn(&self) {
        self.retained.withdrawn().await;
    }
}

pub(super) type RecoveryOwners =
    crate::provider_connection::session_rpc::RegistryOwners<ModelSelectionRuntime, ApprovalLease>;

impl Inventory {
    /// Each fixture agent has one independently admitted completion writer.
    pub(super) fn outcome_writer(&self) -> SubjectPrincipal {
        match self.resolver.revision().agent_id.as_str() {
            "agent" => outcome_writer(),
            "review-agent" => SubjectPrincipal::from_tokens("service", "remy").unwrap(),
            _ => panic!("unregistered fixture writer"),
        }
    }

    pub(super) fn deployment(&self) -> RegistryReadyPlanInventory {
        RegistryReadyPlanInventory {
            registry: registry_config(),
            artifacts: artifact_config(),
            key: self.key.clone(),
            plan_digest: self.plan_digest,
            interpreter: self.interpreter.clone(),
            revision_deadline: self.deadline,
        }
    }

    pub(super) async fn reopen(&self, js: &Context) -> RegistryReadyPlan<ModelSelectionRuntime, ApprovalLease> {
        let policy = ApprovalLease::acquire(&self.model_policy, self.deadline);
        RegistryReadyPlan::open(js, &self.deployment(), &self.resolver, policy)
            .await
            .unwrap()
    }
}
