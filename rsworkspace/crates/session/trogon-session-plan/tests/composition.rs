#![allow(clippy::expect_used, clippy::unwrap_used)]

mod support;

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::{
    CombinedLease, DecodedPlan, DelegationAuthority, PlanAdmission, PlanOwnerConfigError, PlanOwnerSet, PlanOwners,
    PlanSourceLease, ReadyPlanOwners, ReadyPlanSource, RegisteredPlanDecoder, RuntimePlanInterpreter,
    SessionSourceAuthority, VerifiedPlanSourceLease,
    wire::{agent, plan},
};
use trogon_session_store::{CreateAdmission, SessionAdmission, SessionAdmissionLease, SessionKey};

#[derive(Clone)]
struct TestInterpreter {
    implementation: agent::AgentImplementation,
    settings_contract: agent::ConfigurationContractRef,
    settings_type_url: String,
    execution_contract: agent::ConfigurationContractRef,
    effective: agent::NativeConfiguration,
}

impl TestInterpreter {
    fn from_plan(value: &plan::SessionExecutionPlan) -> Self {
        Self {
            implementation: value.implementation.as_option().unwrap().clone(),
            settings_contract: value.runtime_settings.contract.as_option().unwrap().clone(),
            settings_type_url: "type.googleapis.com/google.protobuf.Empty".into(),
            execution_contract: value.execution_contract.as_option().unwrap().clone(),
            effective: value.effective_runtime_configuration.as_option().unwrap().clone(),
        }
    }
}

impl RuntimePlanInterpreter for TestInterpreter {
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
    ) -> Result<agent::NativeConfiguration, trogon_session_plan::PlanError> {
        Ok(self.effective.clone())
    }
}

#[derive(Clone)]
struct TestAuthority {
    live: watch::Receiver<bool>,
    deadline: Instant,
}

impl SessionAdmissionLease for TestAuthority {
    type Error = trogon_session_plan::PlanError;

    fn require_live(&self) -> Result<(), Self::Error> {
        if *self.live.borrow() && Instant::now() < self.deadline {
            Ok(())
        } else {
            Err(trogon_session_plan::PlanError::AuthorityWithdrawn)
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
struct TestSource {
    namespace: NatsToken,
    authority: TestAuthority,
    calls: Arc<AtomicUsize>,
}

impl SessionSourceAuthority for TestSource {
    type Lease = TestAuthority;

    fn namespace(&self) -> &NatsToken {
        &self.namespace
    }

    async fn authorize_source(
        &self,
        _caller: &SubjectPrincipal,
        _key: &SessionKey,
    ) -> Result<Self::Lease, trogon_session_plan::PlanError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.authority.clone())
    }
}

#[derive(Clone)]
struct TestPlans {
    namespace: NatsToken,
    lease: VerifiedPlanSourceLease<TestAuthority, TestInterpreter>,
}

impl ReadyPlanSource for TestPlans {
    type Lease = VerifiedPlanSourceLease<TestAuthority, TestInterpreter>;

    fn namespace(&self) -> &NatsToken {
        &self.namespace
    }

    async fn admit_plan(
        &self,
        _context: trogon_session_plan::PlanOwnerContext<'_>,
    ) -> Result<Self::Lease, trogon_session_plan::PlanError> {
        Ok(self.lease.clone())
    }
}

struct TestDelegation {
    namespace: NatsToken,
    authority: TestAuthority,
}

impl DelegationAuthority for TestDelegation {
    type Lease = TestAuthority;

    fn namespace(&self) -> &NatsToken {
        &self.namespace
    }

    async fn authorize_delegation(
        &self,
        _context: trogon_session_plan::DelegationOwnerContext<'_>,
    ) -> Result<Self::Lease, trogon_session_plan::PlanError> {
        Ok(self.authority.clone())
    }
}

struct Fixture {
    namespace: NatsToken,
    plan: plan::SessionExecutionPlan,
    interpreter: TestInterpreter,
    original: Vec<u8>,
    authority: TestAuthority,
    live: watch::Sender<bool>,
}

fn fixture() -> Fixture {
    let namespace = NatsToken::new("fixture").unwrap();
    let mut value = support::valid_plan();
    let interpreter = TestInterpreter::from_plan(&value);
    let configuration = agent::AgentConfiguration {
        runtime: value.implementation.clone(),
        settings: buffa_types::google::protobuf::Any {
            type_url: interpreter.settings_type_url.clone(),
            value: Vec::new().into(),
            ..Default::default()
        }
        .into(),
        contract_version: 1,
        description: "composition test".into(),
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
    let (live, receiver) = watch::channel(true);
    let authority = TestAuthority {
        live: receiver,
        deadline: Instant::now() + Duration::from_secs(30),
    };
    Fixture {
        namespace,
        plan: value,
        interpreter,
        original,
        authority,
        live,
    }
}

fn decoded(value: &plan::SessionExecutionPlan) -> DecodedPlan {
    let stored = support::stored_bytes(value.encode_to_vec());
    RegisteredPlanDecoder::new(support::contract())
        .unwrap()
        .decode(&stored)
        .unwrap()
}

fn make_plans(fixture: &Fixture) -> TestPlans {
    let revision = fixture.plan.agent_revision.as_option().unwrap().clone();
    let lease = VerifiedPlanSourceLease::new(
        fixture.authority.clone(),
        revision,
        fixture.original.clone(),
        None,
        fixture.plan.project_id.value.clone(),
        fixture.interpreter.clone(),
    )
    .unwrap();
    TestPlans {
        namespace: fixture.namespace.clone(),
        lease,
    }
}

fn make_source(fixture: &Fixture) -> TestSource {
    TestSource {
        namespace: fixture.namespace.clone(),
        authority: fixture.authority.clone(),
        calls: Arc::new(AtomicUsize::new(0)),
    }
}

#[test]
fn ready_plan_owners_require_one_namespace_across_owner_clients() {
    let fixture = fixture();
    let source = Arc::new(TestSource {
        namespace: NatsToken::new("source").unwrap(),
        ..make_source(&fixture)
    });
    let matching_plans = Arc::new(make_plans(&fixture));
    assert_eq!(
        ReadyPlanOwners::new(fixture.namespace.clone(), source, matching_plans).err(),
        Some(PlanOwnerConfigError::NamespaceMismatch("source"))
    );

    let source = Arc::new(make_source(&fixture));
    let plans = Arc::new(TestPlans {
        namespace: NatsToken::new("plan").unwrap(),
        ..make_plans(&fixture)
    });
    assert_eq!(
        ReadyPlanOwners::new(fixture.namespace.clone(), source, plans).err(),
        Some(PlanOwnerConfigError::NamespaceMismatch("plan"))
    );

    let source = Arc::new(make_source(&fixture));
    let plans = Arc::new(make_plans(&fixture));
    let delegation = Arc::new(TestDelegation {
        namespace: NatsToken::new("other").unwrap(),
        authority: fixture.authority.clone(),
    });
    assert_eq!(
        PlanOwnerSet::new(fixture.namespace.clone(), source, plans, delegation).err(),
        Some(PlanOwnerConfigError::NamespaceMismatch("delegation"))
    );
}

#[tokio::test]
async fn ready_plan_owners_reject_a_foreign_session_namespace_before_calling_an_owner() {
    let fixture = fixture();
    let source = Arc::new(make_source(&fixture));
    let calls = Arc::clone(&source.calls);
    let owners = ReadyPlanOwners::new(fixture.namespace.clone(), source, Arc::new(make_plans(&fixture))).unwrap();
    let caller = SubjectPrincipal::from_tokens("service", "broker").unwrap();
    let foreign = SessionKey::new(NatsToken::new("foreign").unwrap(), "parent-example").unwrap();

    assert_eq!(
        owners.authorize_source(&caller, &foreign).await.err(),
        Some(trogon_session_plan::PlanError::OriginalSourceMismatch)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ready_plan_owners_return_the_exact_owned_revision_and_original_bytes() {
    let fixture = fixture();
    let owners = ReadyPlanOwners::new(
        fixture.namespace.clone(),
        Arc::new(make_source(&fixture)),
        Arc::new(make_plans(&fixture)),
    )
    .unwrap();
    let decoded = decoded(&fixture.plan);
    let caller = SubjectPrincipal::from_tokens("service", "broker").unwrap();
    let key = SessionKey::new(fixture.namespace.clone(), fixture.plan.session_id.as_deref().unwrap()).unwrap();

    let lease = owners
        .admit_plan(trogon_session_plan::PlanOwnerContext {
            caller: &caller,
            key: &key,
            plan: &decoded,
        })
        .await
        .unwrap();

    assert_eq!(lease.revision(), fixture.plan.agent_revision.as_option().unwrap());
    assert_eq!(lease.project_id(), fixture.plan.project_id.value);
    assert_eq!(lease.original_configuration().unwrap(), fixture.original);
}

#[tokio::test]
async fn ready_plan_owners_reject_a_plan_that_names_a_different_revision_or_project() {
    let fixture = fixture();
    let owners = ReadyPlanOwners::new(
        fixture.namespace.clone(),
        Arc::new(make_source(&fixture)),
        Arc::new(make_plans(&fixture)),
    )
    .unwrap();
    let caller = SubjectPrincipal::from_tokens("service", "broker").unwrap();
    let key = SessionKey::new(fixture.namespace.clone(), fixture.plan.session_id.as_deref().unwrap()).unwrap();

    let mut other_revision = fixture.plan.clone();
    other_revision.agent_revision.get_or_insert_default().revision_number += 1;
    let other_revision = decoded(&other_revision);
    assert_eq!(
        owners
            .admit_plan(trogon_session_plan::PlanOwnerContext {
                caller: &caller,
                key: &key,
                plan: &other_revision,
            })
            .await
            .err(),
        Some(trogon_session_plan::PlanError::OriginalSourceMismatch)
    );

    let mut other_project = fixture.plan.clone();
    other_project.project_id.get_or_insert_default().value = "other-project".into();
    let other_project = decoded(&other_project);
    assert_eq!(
        owners
            .admit_plan(trogon_session_plan::PlanOwnerContext {
                caller: &caller,
                key: &key,
                plan: &other_project,
            })
            .await
            .err(),
        Some(trogon_session_plan::PlanError::OriginalSourceMismatch)
    );
}

#[tokio::test]
async fn public_plan_admission_accepts_the_composed_owner_backed_lease() {
    let fixture = fixture();
    let owners = ReadyPlanOwners::new(
        fixture.namespace.clone(),
        Arc::new(make_source(&fixture)),
        Arc::new(make_plans(&fixture)),
    )
    .unwrap();
    let admission = PlanAdmission::new(
        RegisteredPlanDecoder::new(support::contract()).unwrap(),
        Arc::new(owners),
    );
    let command = trogon_session_plan::wire::session::CreateSession {
        session_id: fixture.plan.session_id.as_deref().unwrap().to_owned(),
        execution_plan: support::stored_bytes(fixture.plan.encode_to_vec()).into(),
        checkout_ref: fixture.plan.working_directory.checkout.clone(),
        candidate_ref: Default::default(),
    };
    let original = command.encode_to_vec();
    let caller = SubjectPrincipal::from_tokens("service", "broker").unwrap();
    let key = SessionKey::new(fixture.namespace.clone(), fixture.plan.session_id.as_deref().unwrap()).unwrap();

    let lease = admission
        .authorize_create(CreateAdmission {
            caller: &caller,
            key: &key,
            command: &command,
            original_command: &original,
        })
        .await
        .unwrap();

    assert_eq!(lease.require_live(), Ok(()));
}

#[test]
fn verified_plan_source_lease_binds_digest_runtime_and_original_deadline() {
    let fixture = fixture();
    let revision = fixture.plan.agent_revision.as_option().unwrap().clone();
    let mut wrong = fixture.original.clone();
    wrong.push(0);
    assert_eq!(
        VerifiedPlanSourceLease::new(
            fixture.authority.clone(),
            revision.clone(),
            wrong,
            None,
            fixture.plan.project_id.value.clone(),
            fixture.interpreter.clone(),
        )
        .err(),
        Some(trogon_session_plan::PlanError::OriginalSourceMismatch)
    );

    let mut wrong_interpreter = fixture.interpreter.clone();
    wrong_interpreter
        .implementation
        .definition_digest
        .get_or_insert_default()
        .value[0] ^= 1;
    assert_eq!(
        VerifiedPlanSourceLease::new(
            fixture.authority.clone(),
            revision.clone(),
            fixture.original.clone(),
            None,
            fixture.plan.project_id.value.clone(),
            wrong_interpreter,
        )
        .err(),
        Some(trogon_session_plan::PlanError::UnsupportedRuntime)
    );

    let lease = VerifiedPlanSourceLease::new(
        fixture.authority.clone(),
        revision,
        fixture.original.clone(),
        None,
        fixture.plan.project_id.value.clone(),
        fixture.interpreter.clone(),
    )
    .unwrap();
    assert_eq!(lease.deadline(), fixture.authority.deadline);
    assert_eq!(lease.original_configuration().unwrap(), fixture.original);
    fixture.live.send_replace(false);
    assert_eq!(
        lease.require_live(),
        Err(trogon_session_plan::PlanError::AuthorityWithdrawn)
    );
    assert_eq!(
        lease.original_configuration().err(),
        Some(trogon_session_plan::PlanError::AuthorityWithdrawn)
    );
}

#[tokio::test]
async fn combined_leases_keep_the_earliest_deadline_and_any_withdrawal() {
    let (first_tx, first_rx) = watch::channel(true);
    let (second_tx, second_rx) = watch::channel(true);
    let first_deadline = Instant::now() + Duration::from_secs(5);
    let first = TestAuthority {
        live: first_rx,
        deadline: first_deadline,
    };
    let second = TestAuthority {
        live: second_rx,
        deadline: Instant::now() + Duration::from_secs(10),
    };
    let lease = CombinedLease::new(first, second);
    assert_eq!(lease.deadline(), first_deadline);
    assert_eq!(lease.require_live(), Ok(()));

    second_tx.send_replace(false);
    assert_eq!(
        lease.require_live(),
        Err(trogon_session_plan::PlanError::AuthorityWithdrawn)
    );
    tokio::time::timeout(Duration::from_millis(50), lease.withdrawn())
        .await
        .unwrap();
    drop(first_tx);
}
