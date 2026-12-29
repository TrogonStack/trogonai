#![allow(clippy::expect_used, clippy::unwrap_used)]

mod support;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use buffa::{Message as _, MessageName};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::{
    ManagedPlanAdmission, ManagedPlanSourceLease, ManagedPrimaryModelResolver, ManagedVerifiedPlanSourceLease,
    PlanError, PlanOwnerContext, PlanOwners, PlanSourceLease, RegisteredPlanDecoder, RuntimePlanInterpreter,
    VerifiedPlanSourceLease,
    wire::{agent, plan, session},
};
use trogon_session_store::{
    CreateAdmission, ReadyPlanAdmission, ReadyPlanAuthority, SessionAdmission, SessionAdmissionLease, SessionKey,
};
use trogonai_proto::session_contracts::trogonai::model_access::provider_connections::v1alpha1::ProviderProtocol;

#[derive(Clone)]
struct Authority {
    live: watch::Receiver<bool>,
    deadline: Instant,
}

impl SessionAdmissionLease for Authority {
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

#[derive(Clone)]
struct Interpreter {
    implementation: agent::AgentImplementation,
    settings_contract: agent::ConfigurationContractRef,
    settings_type_url: String,
    execution_contract: agent::ConfigurationContractRef,
    effective: agent::NativeConfiguration,
}

impl RuntimePlanInterpreter for Interpreter {
    fn implementation(&self) -> &agent::AgentImplementation {
        &self.implementation
    }

    fn settings_contract(&self) -> &agent::ConfigurationContractRef {
        &self.settings_contract
    }

    fn settings_type_url(&self) -> &str {
        &self.settings_type_url
    }

    fn execution_contract(&self) -> &agent::ConfigurationContractRef {
        &self.execution_contract
    }

    fn validate_and_project(
        &self,
        _original: &agent::AgentConfiguration,
        _plan: &plan::SessionExecutionPlan,
    ) -> Result<agent::NativeConfiguration, PlanError> {
        Ok(self.effective.clone())
    }
}

#[derive(Clone)]
struct Resolver {
    primary: plan::ResolvedModel,
    refuse: bool,
    expected_project: String,
    expected_revision: agent::AgentRevisionRef,
}

impl ManagedPrimaryModelResolver for Resolver {
    fn resolve_primary(
        &self,
        original: &agent::AgentConfiguration,
        revision: &agent::AgentRevisionRef,
        project_id: &str,
    ) -> Result<plan::ResolvedModel, PlanError> {
        if self.refuse || original.description != "managed source" {
            return Err(PlanError::SourceUnavailable);
        }
        if project_id != self.expected_project || revision != &self.expected_revision {
            return Err(PlanError::OriginalSourceMismatch);
        }
        Ok(self.primary.clone())
    }
}

struct Fixture {
    source_live: watch::Sender<bool>,
    policy_live: watch::Sender<bool>,
    source_authority: Authority,
    policy: Authority,
    verified: VerifiedPlanSourceLease<Authority, Interpreter>,
    original: Vec<u8>,
    configuration: agent::AgentConfiguration,
    plan: plan::SessionExecutionPlan,
    primary: plan::ResolvedModel,
    resolver: Resolver,
    policy_deadline: Instant,
}

fn primary_model() -> plan::ResolvedModel {
    let pin = json!({
        "versionRef":{"modelId":"catalog-model", "version":"1"},
        "definitionDigest":support::digest(b"model")
    });
    let mut selection = pin.clone();
    selection["parameters"] = json!({
        "contract":{"messageType":"google.protobuf.Empty", "version":"1", "definitionDigest":support::digest(b"params")},
        "configurationBytes":"", "configurationDigest":support::digest(b"")
    });
    let selection: agent::ModelSelection = serde_json::from_value(selection).unwrap();
    serde_json::from_value(json!({
        "selection":selection,
        "route":{
            "contractVersion":1,
            "contract":{"messageType":plan::ResolvedModelRoute::FULL_NAME, "version":"1", "definitionDigest":support::digest(b"route")},
            "modelSelectionDigest":support::digest(&selection.encode_to_vec()),
            "providerModel":{"value":"gpt-4.1-2025-04-14"},
            "protocol":ProviderProtocol::OpenaiResponses,
            "driver":{
                "driverId":"responses", "version":"1", "definitionDigest":support::digest(b"driver"),
                "translationContract":{"messageType":"example.Translation", "version":"1", "definitionDigest":support::digest(b"translation")}
            },
            "connectionId":{"value":"approved-connection"},
            "connectionConfigurationDigest":support::digest(b"connection"),
            "credentialBindingId":{"value":"approved-binding"},
            "credentialConfigurationDigest":support::digest(b"binding"),
            "catalogPin":pin
        }
    }))
    .unwrap()
}

fn fixture() -> Fixture {
    let mut value = support::valid_plan();
    value.contract = RegisteredPlanDecoder::managed_primary_contract().into();
    let interpreter = interpreter_from(&value);
    let configuration = agent::AgentConfiguration {
        runtime: value.implementation.clone(),
        settings: buffa_types::google::protobuf::Any {
            type_url: interpreter.settings_type_url.clone(),
            value: Vec::new().into(),
            ..Default::default()
        }
        .into(),
        contract_version: 1,
        description: "managed source".into(),
        ..Default::default()
    };
    let original = configuration.encode_to_vec();
    let reference = agent::AgentConfigurationRef {
        configuration_digest: agent::Digest {
            algorithm: "sha256".into(),
            value: Sha256::digest(&original).to_vec(),
        }
        .into(),
    };
    value.effective_configuration = reference.clone().into();
    value.agent_revision.get_or_insert_default().configuration = reference.into();
    let primary = primary_model();
    value.model_access = plan::ModelAccessProfile {
        profile: Some(plan::model_access_profile::Profile::Managed(Box::new(
            plan::ManagedModels {
                primary: primary.clone().into(),
                auxiliary: vec![],
            },
        ))),
    }
    .into();

    let (source_live, source_rx) = watch::channel(true);
    let (policy_live, policy_rx) = watch::channel(true);
    let source_deadline = Instant::now() + Duration::from_secs(30);
    let policy_deadline = Instant::now() + Duration::from_secs(20);
    let source_authority = Authority {
        live: source_rx,
        deadline: source_deadline,
    };
    let policy = Authority {
        live: policy_rx,
        deadline: policy_deadline,
    };
    let revision = value.agent_revision.as_option().unwrap().clone();
    let verified = VerifiedPlanSourceLease::new(
        source_authority.clone(),
        revision.clone(),
        original.clone(),
        None,
        value.project_id.value.clone(),
        interpreter,
    )
    .unwrap();
    let resolver = Resolver {
        primary: primary.clone(),
        refuse: false,
        expected_project: value.project_id.value.clone(),
        expected_revision: revision,
    };
    Fixture {
        source_live,
        policy_live,
        source_authority,
        policy,
        verified,
        original,
        configuration,
        plan: value,
        primary,
        resolver,
        policy_deadline,
    }
}

fn managed_lease(fixture: &Fixture) -> ManagedVerifiedPlanSourceLease<Authority, Interpreter, Authority> {
    ManagedVerifiedPlanSourceLease::new(fixture.verified.clone(), fixture.policy.clone(), &fixture.resolver).unwrap()
}

#[test]
fn managed_verified_lease_binds_resolved_primary_and_earliest_deadline() {
    let fixture = fixture();
    let lease = managed_lease(&fixture);
    assert_eq!(lease.deadline(), fixture.policy_deadline);
    assert_eq!(lease.project_id(), fixture.plan.project_id.value);
    assert_eq!(lease.revision(), fixture.plan.agent_revision.as_option().unwrap());
    assert_eq!(lease.original_configuration().unwrap(), fixture.original);
    assert_eq!(lease.primary_model(&fixture.configuration).unwrap(), fixture.primary);
    assert_eq!(lease.candidate(), None);
}

fn interpreter_from(plan: &plan::SessionExecutionPlan) -> Interpreter {
    Interpreter {
        implementation: plan.implementation.as_option().unwrap().clone(),
        settings_contract: plan.runtime_settings.contract.as_option().unwrap().clone(),
        settings_type_url: "type.googleapis.com/google.protobuf.Empty".into(),
        execution_contract: plan.execution_contract.as_option().unwrap().clone(),
        effective: plan.effective_runtime_configuration.as_option().unwrap().clone(),
    }
}

#[test]
fn primary_resolution_preserves_original_field_order_and_rejects_duplicates() {
    let fixture = fixture();
    let bind = |bytes: Vec<u8>| {
        let mut resolver = fixture.resolver.clone();
        resolver
            .expected_revision
            .configuration
            .get_or_insert_default()
            .configuration_digest = agent::Digest {
            algorithm: "sha256".into(),
            value: Sha256::digest(&bytes).to_vec(),
        }
        .into();
        let source = VerifiedPlanSourceLease::new(
            fixture.source_authority.clone(),
            resolver.expected_revision.clone(),
            bytes,
            None,
            resolver.expected_project.clone(),
            interpreter_from(&fixture.plan),
        )?;
        ManagedVerifiedPlanSourceLease::new(source, fixture.policy.clone(), &resolver)
    };
    // Move the final description field before the runtime and settings.
    let mut reordered = fixture.original.clone();
    let length = fixture.configuration.description.len() + 2;
    reordered.rotate_right(length);
    assert_ne!(reordered, fixture.original);
    let lease = bind(reordered.clone()).unwrap();
    assert_eq!(lease.original_configuration().unwrap(), reordered);
    assert_eq!(lease.primary_model(&fixture.configuration).unwrap(), fixture.primary);
    reordered.extend_from_within(..length);
    assert_eq!(bind(reordered).err(), Some(PlanError::Wire));
}

#[test]
fn managed_verified_lease_refuses_candidates_and_untrusted_projection() {
    let fixture = fixture();
    let with_candidate = VerifiedPlanSourceLease::new(
        fixture.source_authority.clone(),
        fixture.plan.agent_revision.as_option().unwrap().clone(),
        fixture.original.clone(),
        Some(session::CandidateRef {
            candidate_id: session::CandidateId {
                value: "candidate".into(),
            }
            .into(),
            ..Default::default()
        }),
        fixture.plan.project_id.value.clone(),
        interpreter_from(&fixture.plan),
    )
    .unwrap();
    assert_eq!(
        ManagedVerifiedPlanSourceLease::new(with_candidate, fixture.policy.clone(), &fixture.resolver).err(),
        Some(PlanError::UnsupportedRuntime)
    );

    let mut refused = fixture.resolver.clone();
    refused.refuse = true;
    assert_eq!(
        ManagedVerifiedPlanSourceLease::new(fixture.verified.clone(), fixture.policy.clone(), &refused).err(),
        Some(PlanError::SourceUnavailable)
    );

    let mut wrong_project = fixture.resolver.clone();
    wrong_project.expected_project = "other-project".into();
    assert_eq!(
        ManagedVerifiedPlanSourceLease::new(fixture.verified.clone(), fixture.policy.clone(), &wrong_project).err(),
        Some(PlanError::OriginalSourceMismatch)
    );
}

#[test]
fn managed_verified_lease_withdraws_on_source_or_policy_loss() {
    let source_case = fixture();
    let lease = managed_lease(&source_case);
    assert_eq!(lease.require_live(), Ok(()));

    source_case.source_live.send_replace(false);
    assert_eq!(lease.require_live(), Err(PlanError::AuthorityWithdrawn));
    assert_eq!(
        lease.primary_model(&source_case.configuration).err(),
        Some(PlanError::AuthorityWithdrawn)
    );
    assert_eq!(
        lease.original_configuration().err(),
        Some(PlanError::AuthorityWithdrawn)
    );

    let policy_case = fixture();
    let policy_lease = managed_lease(&policy_case);
    policy_case.policy_live.send_replace(false);
    assert_eq!(policy_lease.require_live(), Err(PlanError::AuthorityWithdrawn));
    assert_eq!(
        policy_lease.primary_model(&policy_case.configuration).err(),
        Some(PlanError::AuthorityWithdrawn)
    );
}

#[test]
fn managed_verified_lease_rejects_a_substituted_original_configuration() {
    let fixture = fixture();
    let lease = managed_lease(&fixture);
    let mut substituted = fixture.configuration.clone();
    substituted.description = "substituted".into();
    assert_eq!(
        lease.primary_model(&substituted).err(),
        Some(PlanError::OriginalSourceMismatch)
    );
}

struct SimpleOwners {
    source: Authority,
    lease: ManagedVerifiedPlanSourceLease<Authority, Interpreter, Authority>,
}

impl PlanOwners for SimpleOwners {
    type SourceLease = Authority;
    type PlanLease = ManagedVerifiedPlanSourceLease<Authority, Interpreter, Authority>;

    async fn authorize_source(
        &self,
        _caller: &SubjectPrincipal,
        _key: &SessionKey,
    ) -> Result<Self::SourceLease, PlanError> {
        self.source.require_live()?;
        Ok(self.source.clone())
    }

    async fn admit_plan(&self, _context: PlanOwnerContext<'_>) -> Result<Self::PlanLease, PlanError> {
        self.lease.require_live()?;
        Ok(self.lease.clone())
    }

    async fn authorize_delegation(
        &self,
        _context: trogon_session_plan::DelegationOwnerContext<'_>,
    ) -> Result<Self::SourceLease, PlanError> {
        Err(PlanError::UnsupportedRuntime)
    }
}

fn managed_command(plan: &plan::SessionExecutionPlan) -> session::CreateSession {
    session::CreateSession {
        session_id: plan.session_id.as_deref().unwrap().to_owned(),
        execution_plan: support::stored_bytes(plan.encode_to_vec()).into(),
        checkout_ref: plan.working_directory.checkout.clone(),
        candidate_ref: Default::default(),
    }
}

fn admission(fixture: &Fixture) -> ManagedPlanAdmission<SimpleOwners> {
    let lease = managed_lease(fixture);
    ManagedPlanAdmission::new(
        RegisteredPlanDecoder::managed_primary_contract(),
        Arc::new(SimpleOwners {
            source: fixture.source_authority.clone(),
            lease,
        }),
    )
    .unwrap()
}

#[tokio::test]
async fn managed_plan_admission_accepts_the_production_managed_lease() {
    let fixture = fixture();
    let admission = admission(&fixture);
    let command = managed_command(&fixture.plan);
    let caller = SubjectPrincipal::from_tokens("person", "fixture").unwrap();
    let key = SessionKey::new(NatsToken::new("fixture").unwrap(), &command.session_id).unwrap();
    let created = admission
        .authorize_create(CreateAdmission {
            caller: &caller,
            key: &key,
            command: &command,
            original_command: &command.encode_to_vec(),
        })
        .await
        .unwrap();
    assert_eq!(created.require_live(), Ok(()));
    assert_eq!(created.deadline(), fixture.policy_deadline);

    let session = session::SessionStarted::decode_from_slice(&command.encode_to_vec()).unwrap();
    let (identity, ready) = admission
        .authorize_ready_plan(ReadyPlanAdmission {
            caller: &caller,
            key: &key,
            session: &session,
            original_session: &session.encode_to_vec(),
        })
        .await
        .unwrap();
    assert_eq!(identity.primary(), &fixture.primary);
    assert_eq!(identity.primary_model_name(), "openai/gpt-4.1-2025-04-14");
    assert_eq!(ready.deadline(), fixture.policy_deadline);
}

#[tokio::test]
async fn managed_plan_admission_refuses_route_substitution_and_policy_loss() {
    let substitution = fixture();
    let substitution_admission = admission(&substitution);
    let mut substituted_primary = substitution.primary.clone();
    substituted_primary
        .route
        .get_or_insert_default()
        .provider_model
        .get_or_insert_default()
        .value = "unapproved-model".into();
    let mut substituted = substitution.plan.clone();
    substituted.model_access = plan::ModelAccessProfile {
        profile: Some(plan::model_access_profile::Profile::Managed(Box::new(
            plan::ManagedModels {
                primary: substituted_primary.into(),
                auxiliary: vec![],
            },
        ))),
    }
    .into();
    let command = managed_command(&substituted);
    let caller = SubjectPrincipal::from_tokens("person", "fixture").unwrap();
    let key = SessionKey::new(NatsToken::new("fixture").unwrap(), &command.session_id).unwrap();
    assert_eq!(
        substitution_admission
            .authorize_create(CreateAdmission {
                caller: &caller,
                key: &key,
                command: &command,
                original_command: &command.encode_to_vec(),
            })
            .await
            .err(),
        Some(PlanError::OriginalSourceMismatch)
    );

    let policy_case = fixture();
    let policy_admission = admission(&policy_case);
    let policy_command = managed_command(&policy_case.plan);
    policy_case.policy_live.send_replace(false);
    assert_eq!(
        policy_admission
            .authorize_create(CreateAdmission {
                caller: &caller,
                key: &key,
                command: &policy_command,
                original_command: &policy_command.encode_to_vec(),
            })
            .await
            .err(),
        Some(PlanError::AuthorityWithdrawn)
    );

    let source_case = fixture();
    let source_admission = admission(&source_case);
    let source_command = managed_command(&source_case.plan);
    source_case.source_live.send_replace(false);
    assert_eq!(
        source_admission
            .authorize_create(CreateAdmission {
                caller: &caller,
                key: &key,
                command: &source_command,
                original_command: &source_command.encode_to_vec(),
            })
            .await
            .err(),
        Some(PlanError::AuthorityWithdrawn)
    );
}

#[test]
fn managed_lease_keeps_retained_configuration_out_of_nested_session_futures() {
    let fixture = fixture();
    let lease = managed_lease(&fixture);
    assert!(std::mem::size_of_val(&lease) <= std::mem::size_of::<usize>());
    let other = lease.clone();
    assert!(std::ptr::eq(lease.interpreter(), other.interpreter()));
    fixture.policy_live.send_replace(false);
    assert_eq!(other.require_live(), Err(PlanError::AuthorityWithdrawn));
}
