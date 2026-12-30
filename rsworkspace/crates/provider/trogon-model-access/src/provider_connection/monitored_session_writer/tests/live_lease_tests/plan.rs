//! Managed plan material and fixture owners.
//!
//! Shaped after
//! `trogon-model-access/.../session/tests/{history,plan}.rs`: a managed
//! CreateSession command plus PlanOwners that admit the retained source for
//! both the seed creator and the monitored writer.

use std::sync::Arc;
use std::time::{Duration, Instant};

use buffa::{Message as _, MessageName};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;
use trogon_identity_types::SubjectPrincipal;
use trogon_session_plan::{
    DelegationOwnerContext, ManagedPlanSourceLease, ModelSelectionRuntime, PlanError, PlanOwnerContext, PlanOwners,
    PlanSourceLease, RegisteredPlanDecoder, RuntimePlanInterpreter,
    wire::{agent, plan, session},
};
use trogon_session_store::{SessionAdmissionLease, SessionKey, wire};
use trogonai_proto::session_contracts::trogonai::model_access::provider_connections::v1alpha1::ProviderProtocol;

use super::{ATTEMPT_ID, SESSION_ID, creator_principal, service_principal, session_key};

const PROJECT: &str = "fixture-project";
const AGENT_ID: &str = "fixture-agent";
const HOST_STORAGE: &str = "fixture-host";
pub(super) const HOST_BYTES: &[u8] = b"host";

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

fn primary_model() -> plan::ResolvedModel {
    let pin = json!({
        "versionRef":{"modelId":"catalog-model", "version":"1"},
        "definitionDigest":digest(b"model")
    });
    let selection = agent::ModelSelection {
        version_ref: agent::ModelVersionRef {
            model_id: "catalog-model".into(),
            version: "1".into(),
        }
        .into(),
        definition_digest: digest(b"model").into(),
        parameters: native("google.protobuf.Empty", vec![]).into(),
    };
    let selection_digest = digest(&selection.encode_to_vec());
    serde_json::from_value(json!({
        "selection": selection,
        "route": {
            "contractVersion": 1,
            "contract": contract(plan::ResolvedModelRoute::FULL_NAME),
            "modelSelectionDigest": selection_digest,
            "providerModel": {"value": "gpt-4.1-2025-04-14"},
            "protocol": ProviderProtocol::OpenaiResponses,
            "driver": {
                "driverId": "responses",
                "version": "1",
                "definitionDigest": digest(b"responses"),
                "translationContract": contract("fixture.Translation")
            },
            "connectionId": {"value": "approved-connection"},
            "connectionConfigurationDigest": digest(b"connection"),
            "credentialBindingId": {"value": "approved-binding"},
            "credentialConfigurationDigest": digest(b"binding"),
            "catalogPin": pin
        }
    }))
    .expect("primary model")
}

/// Host artifact claim used by StartExecutionAttempt pins.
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

/// Live source lease retained across create and attempt start.
#[derive(Clone)]
pub(super) struct LiveSource {
    live: watch::Receiver<bool>,
    deadline: Instant,
}

impl SessionAdmissionLease for LiveSource {
    type Error = PlanError;

    fn require_live(&self) -> Result<(), Self::Error> {
        if *self.live.borrow() && Instant::now() < self.deadline {
            Ok(())
        } else {
            Err(PlanError::AuthorityWithdrawn)
        }
    }

    fn deadline(&self) -> Instant {
        self.deadline
    }

    async fn withdrawn(&self) {
        let mut live = self.live.clone();
        while *live.borrow_and_update() {
            if live.changed().await.is_err() {
                return;
            }
        }
    }
}

/// Retained managed plan source. Mirrors plan.rs Owners' verified lease shape
/// without provisioning the Team registry streams.
#[derive(Clone)]
pub(super) struct ManagedSource {
    source: LiveSource,
    revision: agent::AgentRevisionRef,
    original: Vec<u8>,
    runtime: ModelSelectionRuntime,
    primary: plan::ResolvedModel,
}

impl PlanSourceLease for ManagedSource {
    fn revision(&self) -> &agent::AgentRevisionRef {
        &self.revision
    }

    fn original_configuration(&self) -> Result<&[u8], PlanError> {
        self.source.require_live()?;
        Ok(&self.original)
    }

    fn candidate(&self) -> Option<&session::CandidateRef> {
        None
    }

    fn project_id(&self) -> &str {
        PROJECT
    }

    fn interpreter(&self) -> &dyn RuntimePlanInterpreter {
        &self.runtime
    }
}

impl ManagedPlanSourceLease for ManagedSource {
    fn primary_model(&self, original: &agent::AgentConfiguration) -> Result<plan::ResolvedModel, PlanError> {
        self.source.require_live()?;
        if original.description != "Managed provider fixture" {
            return Err(PlanError::SourceUnavailable);
        }
        Ok(self.primary.clone())
    }
}

impl SessionAdmissionLease for ManagedSource {
    type Error = PlanError;

    fn require_live(&self) -> Result<(), Self::Error> {
        self.source.require_live()
    }

    fn deadline(&self) -> Instant {
        self.source.deadline()
    }

    async fn withdrawn(&self) {
        self.source.withdrawn().await;
    }
}

/// Plan owners shared by the seed creator and the monitored writer.
pub(super) struct FixtureOwners {
    live: watch::Receiver<bool>,
    deadline: Instant,
    key: SessionKey,
    plan: ManagedSource,
    creator: SubjectPrincipal,
    writer: SubjectPrincipal,
}

impl FixtureOwners {
    fn authorize(&self, caller: &SubjectPrincipal, key: &SessionKey) -> Result<LiveSource, PlanError> {
        if (caller != &self.creator && caller != &self.writer) || key != &self.key {
            return Err(PlanError::SourceUnavailable);
        }
        LiveSource {
            live: self.live.clone(),
            deadline: self.deadline,
        }
        .require_live()?;
        Ok(LiveSource {
            live: self.live.clone(),
            deadline: self.deadline,
        })
    }
}

impl PlanOwners for FixtureOwners {
    type SourceLease = LiveSource;
    type PlanLease = ManagedSource;

    async fn authorize_source(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
    ) -> Result<Self::SourceLease, PlanError> {
        self.authorize(caller, key)
    }

    async fn admit_plan(&self, context: PlanOwnerContext<'_>) -> Result<Self::PlanLease, PlanError> {
        self.authorize(context.caller, context.key)?;
        self.plan.source.require_live()?;
        if context.plan.value().agent_revision.agent_id != self.plan.revision.agent_id {
            return Err(PlanError::SourceUnavailable);
        }
        Ok(self.plan.clone())
    }

    async fn authorize_delegation(&self, _context: DelegationOwnerContext<'_>) -> Result<Self::SourceLease, PlanError> {
        Err(PlanError::UnsupportedRuntime)
    }
}

/// Managed CreateSession material for SESSION_ID, plus live owners.
pub(super) fn managed_material() -> (Arc<FixtureOwners>, wire::CreateSession, [u8; 32], watch::Sender<bool>) {
    let primary = primary_model();
    let selection = primary.selection.as_option().expect("selection").clone();
    let settings = native(agent::ModelSelection::FULL_NAME, selection.encode_to_vec());
    let implementation: agent::AgentImplementation = serde_json::from_value(json!({
        "registeredExtension":{"extensionId":"runtime","version":"1"},
        "definitionDigest": digest(b"runtime")
    }))
    .expect("implementation");
    let mut source = agent::AgentConfiguration {
        runtime: implementation.clone().into(),
        contract_version: 1,
        description: "Managed provider fixture".into(),
        ..Default::default()
    };
    let any = source.settings.get_or_insert_default();
    any.type_url = agent::ModelSelection::TYPE_URL.into();
    any.value = settings.configuration_bytes.clone().into();
    let original = source.encode_to_vec();
    let configuration = agent::AgentConfigurationRef {
        configuration_digest: digest(&original).into(),
    };
    let revision = agent::AgentRevisionRef {
        agent_id: AGENT_ID.into(),
        revision_number: 1,
        configuration: configuration.clone().into(),
    };
    let directory: plan::WorkingDirectory = serde_json::from_value(json!({
        "checkout":{"checkoutId":"checkout","uri":"git+ssh://example.test/project","revision":"revision"},
        "relativePath":"", "filesystemContract": contract("fixture.Filesystem")
    }))
    .expect("directory");
    let contract_ref = RegisteredPlanDecoder::managed_primary_contract();
    let execution_contract = settings.contract.as_option().expect("settings contract").clone();
    let plan_value: plan::SessionExecutionPlan = serde_json::from_value(json!({
        "contractVersion": 1,
        "contract": contract_ref,
        "sessionId": SESSION_ID,
        "projectId": {"value": PROJECT},
        "agentRevision": revision.clone(),
        "effectiveConfiguration": configuration,
        "implementation": implementation.clone(),
        "runtimeSettings": settings.clone(),
        "effectiveRuntimeConfiguration": settings,
        "variables": {"values": {}},
        "modelAccess": {"managed": {"primary": primary.clone()}},
        "compaction": {"noPlatformCompaction": {}},
        "executionContract": execution_contract,
        "workingDirectory": directory.clone()
    }))
    .expect("managed plan");
    let plan_bytes = plan_value.encode_to_vec();
    let plan_digest: [u8; 32] = Sha256::digest(&plan_bytes).into();
    let command = wire::CreateSession {
        session_id: SESSION_ID.into(),
        checkout_ref: plan_value.working_directory.checkout.clone(),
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
    let runtime = ModelSelectionRuntime::new(
        implementation,
        contract(agent::ModelSelection::FULL_NAME),
        contract("google.protobuf.Empty"),
        directory,
    )
    .expect("model selection runtime");
    let (live_tx, live_rx) = watch::channel(true);
    let deadline = Instant::now() + Duration::from_secs(60);
    let source = LiveSource {
        live: live_rx.clone(),
        deadline,
    };
    let owners = FixtureOwners {
        live: live_rx,
        deadline,
        key: session_key(),
        plan: ManagedSource {
            source,
            revision,
            original,
            runtime,
            primary,
        },
        creator: creator_principal(),
        writer: service_principal("writer"),
    };
    (Arc::new(owners), command, plan_digest, live_tx)
}

pub(super) fn start_command(plan_digest: [u8; 32]) -> wire::StartExecutionAttempt {
    let mut command = wire::StartExecutionAttempt {
        session_id: SESSION_ID.into(),
        execution_attempt_id: ATTEMPT_ID.into(),
        attempt_number: 1,
        session_execution_plan_digest: wire::Digest {
            algorithm: "sha256".into(),
            value: plan_digest.to_vec(),
        }
        .into(),
        host_artifact_ref: host_artifact_ref().into(),
        authenticated_remote_subject: Some("writer".into()),
        ..Default::default()
    };
    command.started_at.get_or_insert_default().seconds = 1;
    command
}
