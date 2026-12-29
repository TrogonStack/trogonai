use super::*;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use buffa::Message as _;
use tokio::sync::watch;
use trogon_session_plan::{
    PlanError, PlanOwnerContext, PlanOwners, PlanSourceLease, RuntimePlanInterpreter, SealedTurnOutcomeEvidence,
};
use trogon_session_store::SessionAdmissionLease;

use crate::provider_connection::{
    settings_rpc::Caller,
    validation::session::{
        AttemptApprovals, ManagedTurnDriveParts, PrimaryTurnIds, RetainedPrimaryCompletionSeal, TurnAccessPins,
        approval_stream_config, compose_managed_turn_owners, managed_turn::SealedPrimaryCompletionEvidence,
        managed_turn_pins,
    },
};

fn principal(kind: &str, id: &str) -> SubjectPrincipal {
    SubjectPrincipal::from_tokens(kind, id).unwrap()
}

fn actor() -> Caller {
    Caller {
        tenant: TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).unwrap(),
        person: principal("person", "reader"),
    }
}

fn journal_config(tenant: &TenantAccount) -> Config {
    Config {
        name: PRIMARY_COMPLETIONS_STREAM.into(),
        subjects: vec![primary_completion_subjects(tenant)],
        deny_purge: true,
        deny_delete: true,
        allow_atomic_publish: true,
        ..Default::default()
    }
}

async fn open_journal(tenant: TenantAccount) -> (JetStreamTestServer, Arc<PrimaryCompletionJournal>) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let authority = Arc::new(history::sealing_authority(&tenant, PRIMARY_COMPLETIONS_STREAM));
    js.create_stream(journal_config(&tenant)).await.unwrap();
    let journal = Arc::new(PrimaryCompletionJournal::open(&js, tenant, authority).await.unwrap());
    (server, journal)
}

fn started_bytes() -> Vec<u8> {
    wire::ExecutionAttemptStarted {
        session_id: "session".into(),
        execution_attempt_id: "attempt-one".into(),
        ..Default::default()
    }
    .encode_to_vec()
}

fn drive_parts<'a>(
    actor: &'a Caller,
    outcome_writer: SubjectPrincipal,
    request_id: Uuid,
    prompt: &'a str,
    original_started: &'a [u8],
) -> ManagedTurnDriveParts<'a> {
    ManagedTurnDriveParts {
        actor,
        outcome_writer,
        key: session_key(),
        plan_digest: [7; 32],
        execution_attempt_id: "attempt-one",
        started_digest: trogon_session_plan::ManagedTurnPins::digest_started(original_started),
        request_id,
        prompt_text: prompt,
    }
}

fn complete_bytes(
    pins: &trogon_session_plan::ManagedTurnPins,
    model: &str,
    text: &str,
) -> (wire::AssistantMessageStarted, Vec<u8>) {
    let start = wire::AssistantMessageStarted {
        session_id: pins.key().session_id().into(),
        turn_id: pins.turn_id().into(),
        message_id: pins.assistant_message_id().into(),
        model: model.into(),
        ..Default::default()
    };
    let complete = wire::CompleteAssistantMessage {
        session_id: pins.key().session_id().into(),
        turn_id: pins.turn_id().into(),
        finish_reason: wire::FinishReason::EndTurn.into(),
        message: wire::CanonicalMessage {
            message_id: pins.assistant_message_id().into(),
            role: wire::MessageRole::Assistant.into(),
            model: Some(model.into()),
            content: vec![wire::ContentBlock {
                kind: Some(wire::content_block::Kind::Text(text.into())),
                ..Default::default()
            }],
            created_at: buffa_types::google::protobuf::Timestamp {
                seconds: 11,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    (start, complete.encode_to_vec())
}

#[derive(Clone)]
struct Decision {
    live: watch::Receiver<bool>,
    deadline: Instant,
}

impl SessionAdmissionLease for Decision {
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
struct Owners {
    decision: Decision,
    allowed: Vec<SubjectPrincipal>,
}

impl PlanOwners for Owners {
    type SourceLease = Decision;
    type PlanLease = Decision;

    async fn authorize_source(
        &self,
        caller: &SubjectPrincipal,
        _key: &SessionKey,
    ) -> Result<Self::SourceLease, PlanError> {
        if !self.allowed.iter().any(|principal| principal == caller) {
            return Err(PlanError::SourceUnavailable);
        }
        self.decision.require_live()?;
        Ok(self.decision.clone())
    }

    async fn admit_plan(&self, context: PlanOwnerContext<'_>) -> Result<Self::PlanLease, PlanError> {
        self.authorize_source(context.caller, context.key).await
    }

    async fn authorize_delegation(
        &self,
        _: trogon_session_plan::DelegationOwnerContext<'_>,
    ) -> Result<Self::SourceLease, PlanError> {
        Err(PlanError::UnsupportedRuntime)
    }
}

impl PlanSourceLease for Decision {
    fn revision(&self) -> &trogon_session_plan::wire::agent::AgentRevisionRef {
        static REVISION: std::sync::OnceLock<trogon_session_plan::wire::agent::AgentRevisionRef> =
            std::sync::OnceLock::new();
        REVISION.get_or_init(|| trogon_session_plan::wire::agent::AgentRevisionRef {
            agent_id: "agent".into(),
            revision_number: 1,
            ..Default::default()
        })
    }

    fn original_configuration(&self) -> Result<&[u8], PlanError> {
        self.require_live()?;
        Ok(b"fixture")
    }

    fn candidate(&self) -> Option<&wire::CandidateRef> {
        None
    }

    fn project_id(&self) -> &str {
        "project"
    }

    fn interpreter(&self) -> &dyn RuntimePlanInterpreter {
        struct Interpreter;
        impl RuntimePlanInterpreter for Interpreter {
            fn implementation(&self) -> &trogon_session_plan::wire::agent::AgentImplementation {
                static IMPLEMENTATION: std::sync::OnceLock<trogon_session_plan::wire::agent::AgentImplementation> =
                    std::sync::OnceLock::new();
                IMPLEMENTATION.get_or_init(Default::default)
            }

            fn settings_contract(&self) -> &trogon_session_plan::wire::agent::ConfigurationContractRef {
                static CONTRACT: std::sync::OnceLock<trogon_session_plan::wire::agent::ConfigurationContractRef> =
                    std::sync::OnceLock::new();
                CONTRACT.get_or_init(Default::default)
            }

            fn settings_type_url(&self) -> &str {
                "type.googleapis.com/google.protobuf.Empty"
            }

            fn execution_contract(&self) -> &trogon_session_plan::wire::agent::ConfigurationContractRef {
                self.settings_contract()
            }

            fn validate_and_project(
                &self,
                _: &trogon_session_plan::wire::agent::AgentConfiguration,
                _: &trogon_session_plan::wire::plan::SessionExecutionPlan,
            ) -> Result<trogon_session_plan::wire::agent::NativeConfiguration, PlanError> {
                Ok(Default::default())
            }
        }
        static INTERPRETER: Interpreter = Interpreter;
        &INTERPRETER
    }
}

fn decision(live: watch::Receiver<bool>) -> Decision {
    Decision {
        live,
        deadline: Instant::now() + Duration::from_secs(30),
    }
}

#[tokio::test]
async fn sealed_evidence_accepts_exact_journal_bytes_and_rejects_tampering() {
    let actor = actor();
    let (_server, journal) = open_journal(actor.tenant.clone()).await;
    let outcome = principal("service", "outcome");
    let started = started_bytes();
    let request_id = Uuid::new_v4();
    let pins = managed_turn_pins(drive_parts(&actor, outcome.clone(), request_id, "hello", &started)).unwrap();
    let seal = RetainedPrimaryCompletionSeal::test_fixture(
        actor.tenant.clone(),
        pins.key().clone(),
        actor.person.clone(),
        *pins.plan_digest(),
        pins.execution_attempt_id(),
        "openai/gpt-4.1",
    );
    let evidence = Arc::new(SealedPrimaryCompletionEvidence::bind(journal.clone(), seal.clone()));
    let (start, original) = complete_bytes(&pins, "openai/gpt-4.1", "hi");
    let invocation = Uuid::parse_str(pins.assistant_message_id()).unwrap();
    let scope = seal.completion_scope(
        invocation,
        pins.prompt_text_digest(),
        pins.outcome_writer(),
        pins.turn_id(),
    );
    journal.stage(&scope, &original).await.unwrap();

    evidence.verify_complete(&pins, &start, &original).await.unwrap();

    let (_start, other_complete) = complete_bytes(&pins, "openai/gpt-4.1", "forged");
    assert_ne!(original, other_complete);
    assert_eq!(
        evidence.verify_complete(&pins, &start, &other_complete).await.err(),
        Some(PlanError::OriginalSourceMismatch)
    );

    let wrong_pins = managed_turn_pins(drive_parts(
        &actor,
        principal("service", "other"),
        request_id,
        "hello",
        &started,
    ))
    .unwrap();
    assert_eq!(
        evidence.verify_complete(&wrong_pins, &start, &original).await.err(),
        Some(PlanError::SourceUnavailable)
    );
}

#[tokio::test]
async fn sealed_journal_rejects_foreign_tenants_and_readers() {
    let actor = actor();
    let (_server, journal) = open_journal(actor.tenant.clone()).await;
    let outcome = principal("service", "outcome");
    let started = started_bytes();
    let request_id = Uuid::new_v4();
    let pins = managed_turn_pins(drive_parts(&actor, outcome.clone(), request_id, "hello", &started)).unwrap();
    let other_tenant = RetainedPrimaryCompletionSeal::test_fixture(
        TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).unwrap(),
        pins.key().clone(),
        actor.person.clone(),
        *pins.plan_digest(),
        pins.execution_attempt_id(),
        "openai/gpt-4.1",
    );
    assert!(
        SealedPrimaryCompletionEvidence::bind(journal.clone(), other_tenant)
            .require_compatible(&pins)
            .is_err()
    );
    let widened = RetainedPrimaryCompletionSeal::test_fixture(
        actor.tenant.clone(),
        pins.key().clone(),
        principal("person", "intruder"),
        *pins.plan_digest(),
        pins.execution_attempt_id(),
        "openai/gpt-4.1",
    );
    assert_eq!(
        SealedPrimaryCompletionEvidence::bind(journal, widened)
            .require_compatible(&pins)
            .err(),
        Some(PlanError::SourceUnavailable)
    );
}

#[tokio::test]
async fn managed_turn_pins_match_drive_turn_ids_and_require_distinct_writer() {
    let actor = actor();
    let started = started_bytes();
    let request_id = Uuid::from_bytes([0xab; 16]);
    let ids = PrimaryTurnIds::derive(request_id, &actor, &session_key());
    let pins = managed_turn_pins(drive_parts(
        &actor,
        principal("service", "outcome"),
        request_id,
        "hello",
        &started,
    ))
    .unwrap();
    assert_eq!(pins.turn_id(), ids.turn);
    assert_eq!(pins.user_message_id(), ids.user.to_string());
    assert_eq!(pins.assistant_message_id(), ids.assistant.to_string());
    assert_eq!(
        pins.prompt_text_digest(),
        &trogon_session_plan::ManagedTurnPins::digest_prompt_text("hello")
    );
    assert_eq!(
        managed_turn_pins(drive_parts(&actor, actor.person.clone(), request_id, "hello", &started)).err(),
        Some(PlanError::InvalidPlan)
    );
}

#[tokio::test]
async fn compose_managed_turn_owners_consumes_exact_approved_turn_and_journal_scope() {
    let actor = actor();
    let (server, journal) = open_journal(actor.tenant.clone()).await;
    let outcome = principal("service", "outcome");
    let started = started_bytes();
    let request_id = Uuid::new_v4();
    let pins = managed_turn_pins(drive_parts(&actor, outcome.clone(), request_id, "hello", &started)).unwrap();
    let seal = RetainedPrimaryCompletionSeal::test_fixture(
        actor.tenant.clone(),
        pins.key().clone(),
        actor.person.clone(),
        *pins.plan_digest(),
        pins.execution_attempt_id(),
        "openai/gpt-4.1",
    );
    assert_eq!(
        pins.prompt_text_digest(),
        &trogon_session_plan::ManagedTurnPins::digest_prompt_text("hello")
    );
    let js = server.jetstream().await;
    js.create_stream(approval_stream_config(&actor.tenant)).await.unwrap();
    let approvals = AttemptApprovals::open(&js, actor.tenant.clone()).await.unwrap();
    let access = TurnAccessPins {
        tenant: actor.tenant.clone(),
        pins: pins.clone(),
    };
    let revision = approvals.approve_turn(&access, 4_102_444_800_000).await.unwrap();
    let approval = approvals.watch_turn(access.clone()).await.unwrap();

    let (_tx, rx) = watch::channel(true);
    let owners = Arc::new(Owners {
        decision: decision(rx),
        allowed: vec![actor.person.clone(), outcome.clone()],
    });
    let turn = compose_managed_turn_owners(
        owners.clone(),
        approval,
        &actor.tenant,
        pins.clone(),
        journal.clone(),
        seal.clone(),
    )
    .unwrap();
    assert_eq!(turn.pins(), &pins);

    // Same turn_id subject cannot host a second digest; a watched decision for
    // different pins is Denied, and into_authorized refuses proposed pins.
    let mismatched = managed_turn_pins(drive_parts(&actor, outcome, request_id, "different", &started)).unwrap();
    assert!(
        approvals
            .watch_turn(TurnAccessPins {
                tenant: actor.tenant.clone(),
                pins: mismatched.clone(),
            })
            .await
            .is_err()
    );
    let replay = approvals.watch_turn(access.clone()).await.unwrap();
    assert!(replay.into_authorized(&actor.tenant, &mismatched).is_err());
    let retained = turn.authorize_source(pins.outcome_writer(), pins.key()).await.unwrap();
    approvals.revoke_turn(&access, revision).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), retained.withdrawn())
        .await
        .unwrap();
    assert!(turn.authorize_source(pins.caller(), pins.key()).await.is_err());
}
