#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;
use std::time::{Duration, Instant};

use tokio::sync::watch;
use trogon_nats::NatsToken;

use crate::{
    DecodedPlan, DelegationSource, PlanSourceLease, RuntimePlanInterpreter,
    wire::{agent, plan},
};

#[derive(Clone)]
struct Decision {
    live: watch::Receiver<bool>,
    deadline: Instant,
}

impl SessionAdmissionLease for Decision {
    type Error = PlanError;

    fn require_live(&self) -> Result<(), Self::Error> {
        if *self.live.borrow() && self.live.has_changed().is_ok() && Instant::now() < self.deadline {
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
        crate::source::live(&self.decision)?;
        Ok(self.decision.clone())
    }

    async fn admit_plan(&self, context: PlanOwnerContext<'_>) -> Result<Self::PlanLease, PlanError> {
        self.authorize_source(context.caller, context.key).await
    }

    async fn authorize_delegation(&self, _: DelegationOwnerContext<'_>) -> Result<Self::SourceLease, PlanError> {
        Err(PlanError::UnsupportedRuntime)
    }
}

impl PlanSourceLease for Decision {
    fn revision(&self) -> &agent::AgentRevisionRef {
        static REVISION: std::sync::OnceLock<agent::AgentRevisionRef> = std::sync::OnceLock::new();
        REVISION.get_or_init(|| agent::AgentRevisionRef {
            agent_id: "agent".into(),
            revision_number: 1,
            ..Default::default()
        })
    }

    fn original_configuration(&self) -> Result<&[u8], PlanError> {
        self.require_live()?;
        Ok(b"fixture")
    }

    fn candidate(&self) -> Option<&session::CandidateRef> {
        None
    }

    fn project_id(&self) -> &str {
        "project"
    }

    fn interpreter(&self) -> &dyn RuntimePlanInterpreter {
        struct Interpreter;
        impl RuntimePlanInterpreter for Interpreter {
            fn implementation(&self) -> &agent::AgentImplementation {
                static IMPLEMENTATION: std::sync::OnceLock<agent::AgentImplementation> = std::sync::OnceLock::new();
                IMPLEMENTATION.get_or_init(Default::default)
            }

            fn settings_contract(&self) -> &agent::ConfigurationContractRef {
                static CONTRACT: std::sync::OnceLock<agent::ConfigurationContractRef> = std::sync::OnceLock::new();
                CONTRACT.get_or_init(Default::default)
            }

            fn settings_type_url(&self) -> &str {
                "type.googleapis.com/google.protobuf.Empty"
            }

            fn execution_contract(&self) -> &agent::ConfigurationContractRef {
                self.settings_contract()
            }

            fn validate_and_project(
                &self,
                _: &agent::AgentConfiguration,
                _: &plan::SessionExecutionPlan,
            ) -> Result<agent::NativeConfiguration, PlanError> {
                Ok(Default::default())
            }
        }
        static INTERPRETER: Interpreter = Interpreter;
        &INTERPRETER
    }
}

struct Evidence {
    allow: bool,
}

impl SealedTurnOutcomeEvidence for Evidence {
    async fn verify_complete(
        &self,
        _: &ManagedTurnPins,
        _: &session::AssistantMessageStarted,
        _: &[u8],
    ) -> Result<(), PlanError> {
        if self.allow {
            Ok(())
        } else {
            Err(PlanError::SourceUnavailable)
        }
    }
}

struct Fixture {
    turn: ManagedTurnOwners<Owners, Decision, Evidence>,
    started: session::ExecutionAttemptStarted,
    original_started: Vec<u8>,
    ready: session::ExecutionAttemptReady,
    identity: ManagedReadyPlanIdentity,
    grant_tx: watch::Sender<bool>,
    source_tx: watch::Sender<bool>,
}

fn principal(kind: &str, id: &str) -> SubjectPrincipal {
    SubjectPrincipal::from_tokens(kind, id).unwrap()
}

fn key() -> SessionKey {
    SessionKey::new(NatsToken::new("fixture").unwrap(), "session-one").unwrap()
}

fn decision(live: watch::Receiver<bool>) -> Decision {
    Decision {
        live,
        deadline: Instant::now() + Duration::from_secs(30),
    }
}

fn fixture(text: &str, evidence: Evidence) -> Fixture {
    let caller = principal("person", "reader");
    let outcome = principal("service", "outcome");
    let started = session::ExecutionAttemptStarted {
        session_id: "session-one".into(),
        execution_attempt_id: "attempt-one".into(),
        ..Default::default()
    };
    let original_started = started.encode_to_vec();
    let ready = session::ExecutionAttemptReady {
        session_id: "session-one".into(),
        execution_attempt_id: "attempt-one".into(),
        ..Default::default()
    };
    let pins = ManagedTurnPins::new(ManagedTurnPinParts {
        caller: caller.clone(),
        outcome_writer: outcome.clone(),
        key: key(),
        plan_digest: [7; 32],
        execution_attempt_id: "attempt-one".into(),
        started_digest: ManagedTurnPins::digest_started(&original_started),
        turn_id: "turn-one".into(),
        user_message_id: "user-msg-1".into(),
        assistant_message_id: "assistant-msg-1".into(),
        prompt_text_digest: ManagedTurnPins::digest_prompt_text(text),
    })
    .unwrap();
    let (source_tx, source_rx) = watch::channel(true);
    let (grant_tx, grant_rx) = watch::channel(true);
    let turn = ManagedTurnOwners::new(
        Arc::new(Owners {
            decision: decision(source_rx),
            allowed: vec![caller, outcome],
        }),
        decision(grant_rx),
        pins,
        Arc::new(evidence),
    )
    .unwrap();
    let identity = ManagedReadyPlanIdentity::test_fixture(key(), *turn.pins().plan_digest(), "openai/gpt-4.1");
    Fixture {
        turn,
        started,
        original_started,
        ready,
        identity,
        grant_tx,
        source_tx,
    }
}

fn attempt<'a>(fixture: &'a Fixture) -> AttemptSource<'a> {
    AttemptSource {
        started: &fixture.started,
        original_started: &fixture.original_started,
        ready: Some(&fixture.ready),
        original_ready: Some(b"ready"),
    }
}

fn prompt_command(text: &str, created_nanos: i32) -> (session::RecordUserMessage, Vec<u8>) {
    let command = session::RecordUserMessage {
        session_id: "session-one".into(),
        turn_id: "turn-one".into(),
        message: session::CanonicalMessage {
            message_id: "user-msg-1".into(),
            role: session::MessageRole::User.into(),
            content: vec![session::ContentBlock {
                kind: Some(session::content_block::Kind::Text(text.into())),
                ..Default::default()
            }],
            created_at: buffa_types::google::protobuf::Timestamp {
                seconds: 10,
                nanos: created_nanos,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
        .into(),
    };
    let original = command.encode_to_vec();
    (command, original)
}

fn complete_command() -> (session::AssistantMessageStarted, Vec<u8>) {
    let start = session::AssistantMessageStarted {
        session_id: "session-one".into(),
        turn_id: "turn-one".into(),
        message_id: "assistant-msg-1".into(),
        model: "openai/gpt-4.1".into(),
        ..Default::default()
    };
    let complete = session::CompleteAssistantMessage {
        session_id: "session-one".into(),
        turn_id: "turn-one".into(),
        finish_reason: session::FinishReason::EndTurn.into(),
        message: session::CanonicalMessage {
            message_id: "assistant-msg-1".into(),
            role: session::MessageRole::Assistant.into(),
            model: Some("openai/gpt-4.1".into()),
            content: vec![session::ContentBlock {
                kind: Some(session::content_block::Kind::Text("hi".into())),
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

#[test]
fn pins_require_independent_outcome_writer_and_distinct_message_ids() {
    let caller = principal("person", "reader");
    assert_eq!(
        ManagedTurnPins::new(ManagedTurnPinParts {
            caller: caller.clone(),
            outcome_writer: caller.clone(),
            key: key(),
            plan_digest: [1; 32],
            execution_attempt_id: "attempt".into(),
            started_digest: [2; 32],
            turn_id: "turn".into(),
            user_message_id: "user".into(),
            assistant_message_id: "assistant".into(),
            prompt_text_digest: [3; 32],
        })
        .err(),
        Some(PlanError::InvalidPlan)
    );
    assert_eq!(
        ManagedTurnPins::new(ManagedTurnPinParts {
            caller,
            outcome_writer: principal("service", "outcome"),
            key: key(),
            plan_digest: [1; 32],
            execution_attempt_id: "attempt".into(),
            started_digest: [2; 32],
            turn_id: "turn".into(),
            user_message_id: "same".into(),
            assistant_message_id: "same".into(),
            prompt_text_digest: [3; 32],
        })
        .err(),
        Some(PlanError::InvalidPlan)
    );
}

#[tokio::test]
async fn prompt_binds_text_digest_not_raw_command_bytes() {
    let fixture = fixture("hello", Evidence { allow: true });
    let (first, first_bytes) = prompt_command("hello", 1);
    let lease = fixture
        .turn
        .authorize_prompt(UserMessageAdmission {
            caller: fixture.turn.pins().caller(),
            key: fixture.turn.pins().key(),
            identity: &fixture.identity,
            command: &first,
            original_command: &first_bytes,
            attempt: attempt(&fixture),
        })
        .await
        .unwrap();
    assert_eq!(lease.require_live(), Ok(()));

    let (second, second_bytes) = prompt_command("hello", 2);
    assert_ne!(first_bytes, second_bytes);
    fixture
        .turn
        .authorize_prompt(UserMessageAdmission {
            caller: fixture.turn.pins().caller(),
            key: fixture.turn.pins().key(),
            identity: &fixture.identity,
            command: &second,
            original_command: &second_bytes,
            attempt: attempt(&fixture),
        })
        .await
        .unwrap();

    let (other, other_bytes) = prompt_command("other", 1);
    assert_eq!(
        fixture
            .turn
            .authorize_prompt(UserMessageAdmission {
                caller: fixture.turn.pins().caller(),
                key: fixture.turn.pins().key(),
                identity: &fixture.identity,
                command: &other,
                original_command: &other_bytes,
                attempt: attempt(&fixture),
            })
            .await
            .err(),
        Some(PlanError::OriginalSourceMismatch)
    );
}

#[tokio::test]
async fn reader_and_outcome_writer_stay_separated() {
    let fixture = fixture("hello", Evidence { allow: true });
    let (command, original) = prompt_command("hello", 1);
    assert_eq!(
        fixture
            .turn
            .authorize_prompt(UserMessageAdmission {
                caller: fixture.turn.pins().outcome_writer(),
                key: fixture.turn.pins().key(),
                identity: &fixture.identity,
                command: &command,
                original_command: &original,
                attempt: attempt(&fixture),
            })
            .await
            .err(),
        Some(PlanError::SourceUnavailable)
    );

    let (start, complete_bytes) = complete_command();
    assert_eq!(
        fixture
            .turn
            .authorize_outcome(AssistantOutcomeAdmission {
                caller: fixture.turn.pins().caller(),
                key: fixture.turn.pins().key(),
                identity: &fixture.identity,
                attempt: attempt(&fixture),
                start: &start,
                command: AssistantOutcomeCommand::Complete(&complete_bytes),
            })
            .await
            .err(),
        Some(PlanError::SourceUnavailable)
    );
    fixture
        .turn
        .authorize_outcome(AssistantOutcomeAdmission {
            caller: fixture.turn.pins().outcome_writer(),
            key: fixture.turn.pins().key(),
            identity: &fixture.identity,
            attempt: attempt(&fixture),
            start: &start,
            command: AssistantOutcomeCommand::Complete(&complete_bytes),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn outcome_requires_sealed_evidence_and_refuses_fail_bypass() {
    let denied = fixture("hello", Evidence { allow: false });
    let allowed = fixture("hello", Evidence { allow: true });
    let (start, complete_bytes) = complete_command();
    assert_eq!(
        denied
            .turn
            .authorize_outcome(AssistantOutcomeAdmission {
                caller: denied.turn.pins().outcome_writer(),
                key: denied.turn.pins().key(),
                identity: &denied.identity,
                attempt: attempt(&denied),
                start: &start,
                command: AssistantOutcomeCommand::Complete(&complete_bytes),
            })
            .await
            .err(),
        Some(PlanError::SourceUnavailable)
    );

    let fail = session::FailAssistantMessage {
        session_id: "session-one".into(),
        turn_id: "turn-one".into(),
        message_id: "assistant-msg-1".into(),
        reason: session::AssistantMessageFailureReason::Error.into(),
        ..Default::default()
    };
    let fail_bytes = fail.encode_to_vec();
    assert_eq!(
        allowed
            .turn
            .authorize_outcome(AssistantOutcomeAdmission {
                caller: allowed.turn.pins().outcome_writer(),
                key: allowed.turn.pins().key(),
                identity: &allowed.identity,
                attempt: attempt(&allowed),
                start: &start,
                command: AssistantOutcomeCommand::Fail(&fail_bytes),
            })
            .await
            .err(),
        Some(PlanError::SourceUnavailable)
    );
}

#[tokio::test]
async fn generation_binds_assistant_id_and_primary_model() {
    let fixture = fixture("hello", Evidence { allow: true });
    let command = session::StartAssistantMessage {
        session_id: "session-one".into(),
        turn_id: "turn-one".into(),
        message_id: "assistant-msg-1".into(),
        model: "openai/gpt-4.1".into(),
        ..Default::default()
    };
    let original = command.encode_to_vec();
    fixture
        .turn
        .authorize_generation(AssistantStartAdmission {
            caller: fixture.turn.pins().caller(),
            key: fixture.turn.pins().key(),
            identity: &fixture.identity,
            command: &command,
            original_command: &original,
            attempt: attempt(&fixture),
        })
        .await
        .unwrap();

    let mut wrong_model = command.clone();
    wrong_model.model = "openai/other".into();
    assert_eq!(
        fixture
            .turn
            .authorize_generation(AssistantStartAdmission {
                caller: fixture.turn.pins().caller(),
                key: fixture.turn.pins().key(),
                identity: &fixture.identity,
                command: &wrong_model,
                original_command: &wrong_model.encode_to_vec(),
                attempt: attempt(&fixture),
            })
            .await
            .err(),
        Some(PlanError::OriginalSourceMismatch)
    );
}

#[tokio::test]
async fn withdrawing_the_turn_grant_blocks_source_and_writes() {
    let fixture = fixture("hello", Evidence { allow: true });
    let lease = fixture
        .turn
        .authorize_source(fixture.turn.pins().caller(), fixture.turn.pins().key())
        .await
        .unwrap();
    fixture.grant_tx.send_replace(false);
    assert_eq!(lease.require_live(), Err(PlanError::AuthorityWithdrawn));
    assert_eq!(
        fixture
            .turn
            .authorize_source(fixture.turn.pins().caller(), fixture.turn.pins().key())
            .await
            .err(),
        Some(PlanError::AuthorityWithdrawn)
    );
}

#[tokio::test]
async fn delegation_stays_refused() {
    let fixture = fixture("hello", Evidence { allow: true });
    let parent = DecodedPlan::test_fixture([0; 32]);
    let child = DecodedPlan::test_fixture([1; 32]);
    assert_eq!(
        PlanOwners::authorize_delegation(
            &fixture.turn,
            DelegationOwnerContext {
                caller: fixture.turn.pins().caller(),
                parent_key: fixture.turn.pins().key(),
                child_key: fixture.turn.pins().key(),
                parent: &parent,
                child: &child,
                binding: &Default::default(),
                original_parent: b"",
                parent_source: &Default::default(),
                attempt: None,
                source: DelegationSource::Dispatch {
                    command: &Default::default(),
                    original_command: b"",
                },
            }
        )
        .await
        .err(),
        Some(PlanError::UnsupportedRuntime)
    );
}

#[tokio::test]
async fn withdrawing_the_source_fences_an_existing_turn_without_revoking_its_grant() {
    let fixture = fixture("hello", Evidence { allow: true });
    let caller = fixture.turn.pins().outcome_writer();
    let key = fixture.turn.pins().key();
    let lease = fixture.turn.authorize_source(caller, key).await.unwrap();
    fixture.source_tx.send_replace(false);
    assert!(lease.require_live().is_err());
    assert!(fixture.turn.authorize_source(caller, key).await.is_err());
    assert!(*fixture.grant_tx.borrow());
}

struct PendingEvidence(tokio::sync::Notify);

impl SealedTurnOutcomeEvidence for PendingEvidence {
    async fn verify_complete(
        &self,
        _: &ManagedTurnPins,
        _: &session::AssistantMessageStarted,
        _: &[u8],
    ) -> Result<(), PlanError> {
        self.0.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn withdrawal_during_journal_verification_cancels_the_pending_read() {
    for withdraw_source in [true, false] {
        let fixture = fixture("hello", Evidence { allow: true });
        let pending = Arc::new(PendingEvidence(tokio::sync::Notify::new()));
        let turn = ManagedTurnOwners::new(
            fixture.turn.owners.clone(),
            fixture.turn.grant.clone(),
            fixture.turn.pins.clone(),
            pending.clone(),
        )
        .unwrap();
        let (start, bytes) = complete_command();
        let operation = turn.authorize_outcome(AssistantOutcomeAdmission {
            caller: turn.pins().outcome_writer(),
            key: turn.pins().key(),
            identity: &fixture.identity,
            attempt: attempt(&fixture),
            start: &start,
            command: AssistantOutcomeCommand::Complete(&bytes),
        });
        let withdraw = async {
            pending.0.notified().await;
            if withdraw_source {
                fixture.source_tx.send_replace(false);
            } else {
                fixture.grant_tx.send_replace(false);
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(operation, withdraw) })
            .await
            .unwrap();
        assert_eq!(result.err(), Some(PlanError::AuthorityWithdrawn));
    }
}
