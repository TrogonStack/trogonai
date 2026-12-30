use super::assistant_starts_tests::append;
use super::assistant_writer_tests::{command, seed_ready};
use super::*;
use trogon_decider_runtime::StreamPosition;
use trogon_session_store::{
    AssistantOutcome, AssistantOutcomeAdmission, AssistantOutcomeAuthority,
    AssistantOutcomeCommand::{self, Complete, Fail},
    ReadyAttemptEvidence, SessionError,
};
use wire::content_block::Kind;

pub(super) fn outcome_writer() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("service", "outcome-writer").unwrap()
}

impl AssistantOutcomeAuthority for FixtureAdmission {
    async fn authorize_assistant_outcome(
        &self,
        material: AssistantOutcomeAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, Self::Error> {
        assert_eq!(material.identity, material.key.session_id());
        assert_eq!(material.start.session_id, material.key.session_id());
        let ready = material.attempt.ready.unwrap();
        assert_eq!(
            ready.execution_attempt_id,
            material.attempt.started.execution_attempt_id
        );
        let id = match material.command {
            Complete(bytes) => wire::CompleteAssistantMessage::decode_from_slice(bytes)
                .unwrap()
                .message
                .message_id
                .clone(),
            Fail(bytes) => wire::FailAssistantMessage::decode_from_slice(bytes).unwrap().message_id,
        };
        assert_eq!(material.start.message_id, id);
        if material.caller != &outcome_writer() {
            return Err(FixturePolicyError);
        }
        Ok(FixtureLease::new(self, false))
    }
}

struct Pending {
    harness: Harness,
    key: SessionKey,
    pinned: wire::Digest,
    start: wire::StartAssistantMessage,
    runtime: SessionRuntime<FaultStore, FixtureAdmission, FixtureCodec>,
    store: Arc<FaultStore>,
}

impl Pending {
    async fn new(mode: usize) -> Self {
        let harness = Harness::new().await;
        let key = key("child");
        let session = started("child", b"original plan");
        let pinned = session.execution_plan.plan_digest.as_option().unwrap().clone();
        seed_ready(&harness, &key, &session).await;
        let start = command();
        harness
            .runtime()
            .start_assistant_message(&caller(), &key, "attempt-one", &pinned, &start.encode_to_vec())
            .await
            .unwrap();
        let (runtime, store) = harness.fault_runtime(mode);
        Self {
            harness,
            key,
            pinned,
            start,
            runtime,
            store,
        }
    }

    fn completion(&self) -> wire::CompleteAssistantMessage {
        wire::CompleteAssistantMessage {
            session_id: self.start.session_id.clone(),
            turn_id: self.start.turn_id.clone(),
            finish_reason: wire::FinishReason::EndTurn.into(),
            message: wire::CanonicalMessage {
                message_id: self.start.message_id.clone(),
                role: wire::MessageRole::Assistant.into(),
                model: Some(self.start.model.clone()),
                content: vec![wire::ContentBlock {
                    kind: Some(Kind::Text("answer".into())),
                    ..Default::default()
                }],
                created_at: buffa_types::google::protobuf::Timestamp {
                    seconds: 10,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
    }

    fn failure(&self) -> wire::FailAssistantMessage {
        wire::FailAssistantMessage {
            session_id: self.start.session_id.clone(),
            turn_id: self.start.turn_id.clone(),
            message_id: self.start.message_id.clone(),
            reason: wire::AssistantMessageFailureReason::Error.into(),
            ..Default::default()
        }
    }

    async fn record(
        &self,
        writer: &SubjectPrincipal,
        outcome: AssistantOutcomeCommand<'_>,
    ) -> Result<StreamPosition, SessionError> {
        self.runtime
            .record_assistant_outcome(writer, &self.key, "attempt-one", &self.pinned, outcome)
            .await
    }

    async fn evidence(&self) -> ReadyAttemptEvidence<String> {
        self.runtime
            .authorize_ready_evidence(&caller(), &self.key, "attempt-one", &self.pinned)
            .await
            .unwrap()
            .unwrap()
    }

    fn appends(&self) -> usize {
        self.store.child_appends.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn completion_reconciles_lost_ack_and_requires_separate_authority_even_on_retry() {
    let pending = Pending::new(1).await;
    let id = &pending.start.message_id;
    let original = pending.completion().encode_to_vec();
    let before = pending.evidence().await;
    assert_eq!(before.pending_turn_starts().next().unwrap().message_id, *id);
    assert!(before.assistant_outcome(id).is_none());
    assert!(matches!(
        pending.record(&caller(), Complete(&original)).await,
        Err(SessionError::Admission(_))
    ));
    assert_eq!(pending.appends(), 0);

    let writer = outcome_writer();
    let head = pending.record(&writer, Complete(&original)).await.unwrap();
    let after = pending.evidence().await;
    assert_eq!(after.position(), head);
    assert_eq!(after.assistant_outcome(id), Some(AssistantOutcome::Completed));
    assert!(!after.has_outcome_anomaly(id));
    assert_eq!(after.pending_turn_starts().count(), 0);
    assert!(matches!(
        pending.record(&caller(), Complete(&original)).await,
        Err(SessionError::Admission(_))
    ));
    assert_eq!(pending.record(&writer, Complete(&original)).await.unwrap(), head);
    let mut changed = pending.completion();
    changed.message.get_or_insert_default().content[0].kind = Some(Kind::Text("different".into()));
    assert!(matches!(
        pending.record(&writer, Complete(&changed.encode_to_vec())).await,
        Err(SessionError::AssistantMessageConflict)
    ));
    assert!(matches!(
        pending.record(&writer, Fail(&pending.failure().encode_to_vec())).await,
        Err(SessionError::AssistantMessageConflict)
    ));
    assert_eq!(pending.appends(), 1);
    assert_eq!(pending.harness.child_events().await.len(), 5);
}

#[tokio::test]
async fn failure_is_terminal_and_cannot_be_replaced_by_a_completion() {
    let pending = Pending::new(0).await;
    let original = pending.failure().encode_to_vec();
    let writer = outcome_writer();
    let head = pending.record(&writer, Fail(&original)).await.unwrap();
    assert_eq!(pending.record(&writer, Fail(&original)).await.unwrap(), head);
    assert!(matches!(
        pending
            .record(&writer, Complete(&pending.completion().encode_to_vec()))
            .await,
        Err(SessionError::AssistantMessageConflict)
    ));
    let after = pending.evidence().await;
    assert_eq!(
        after.assistant_outcome(&pending.start.message_id),
        Some(AssistantOutcome::Failed)
    );
    assert!(!after.has_outcome_anomaly(&pending.start.message_id));
    assert_eq!(after.pending_turn_starts().count(), 0);
    assert_eq!(pending.appends(), 1);
}

#[tokio::test]
async fn wrong_model_or_turn_conflicts_with_the_recorded_start() {
    let pending = Pending::new(0).await;
    let writer = outcome_writer();
    let mut model = pending.completion();
    model.message.get_or_insert_default().model = Some("openai/other".into());
    let mut turn = pending.completion();
    turn.turn_id = "turn-two".into();
    let mut failed = pending.failure();
    failed.turn_id = "turn-two".into();
    for command in [
        Complete(&model.encode_to_vec()),
        Complete(&turn.encode_to_vec()),
        Fail(&failed.encode_to_vec()),
    ] {
        assert!(matches!(
            pending.record(&writer, command).await,
            Err(SessionError::AssistantMessageConflict)
        ));
    }
    assert_eq!(pending.appends(), 0);
    assert_eq!(pending.evidence().await.pending_turn_starts().count(), 1);
}

#[tokio::test]
async fn malformed_outcomes_leave_the_generation_pending() {
    let pending = Pending::new(0).await;
    let writer = outcome_writer();
    type Mutation = fn(&mut wire::CompleteAssistantMessage);
    let cases: &[(&str, Mutation)] = &[
        ("noncanonical UUID", |c| {
            c.message.get_or_insert_default().message_id = Uuid::new_v4().simple().to_string()
        }),
        ("wrong role", |c| {
            c.message.get_or_insert_default().role = wire::MessageRole::User.into()
        }),
        ("missing time", |c| {
            c.message.get_or_insert_default().created_at = Default::default()
        }),
        ("empty text", |c| {
            c.message.get_or_insert_default().content[0].kind = Some(Kind::Text(String::new()))
        }),
        ("multiple blocks", |c| {
            let blocks = &mut c.message.get_or_insert_default().content;
            blocks.push(blocks[0].clone());
        }),
        ("non-text", |c| {
            c.message.get_or_insert_default().content[0].kind = Some(Kind::RedactedThinking(vec![1]))
        }),
        ("wrong finish reason", |c| {
            c.finish_reason = wire::FinishReason::MaxTokens.into()
        }),
    ];
    for (case, mutate) in cases {
        let mut completion = pending.completion();
        mutate(&mut completion);
        assert!(
            matches!(
                pending.record(&writer, Complete(&completion.encode_to_vec())).await,
                Err(SessionError::MalformedWire)
            ),
            "{case}"
        );
    }
    let mut no_reason = pending.failure();
    no_reason.reason = wire::AssistantMessageFailureReason::Unspecified.into();
    let mut detail = pending.failure();
    detail.detail = Some("fixture detail".into());
    let mut nil = pending.failure();
    nil.message_id = Uuid::nil().to_string();
    for failure in [no_reason, detail, nil] {
        assert!(matches!(
            pending.record(&writer, Fail(&failure.encode_to_vec())).await,
            Err(SessionError::MalformedWire)
        ));
    }
    assert_eq!(pending.appends(), 0);
    assert_eq!(pending.evidence().await.pending_turn_starts().count(), 1);
}

#[tokio::test]
async fn delayed_failure_after_completion_is_flagged_without_changing_the_first_outcome() {
    let pending = Pending::new(2).await;
    let writer = outcome_writer();
    let id = &pending.start.message_id;
    let failure = pending.failure().encode_to_vec();
    assert!(matches!(
        pending.record(&writer, Fail(&failure)).await,
        Err(SessionError::AppendUnknown)
    ));
    assert_eq!(pending.appends(), 1);
    assert_eq!(pending.evidence().await.pending_turn_starts().count(), 1);
    let completion = pending.completion().encode_to_vec();
    let head = pending.record(&writer, Complete(&completion)).await.unwrap();
    let before = pending.evidence().await;
    assert_eq!(before.assistant_outcome(id), Some(AssistantOutcome::Completed));
    assert!(!before.has_outcome_anomaly(id));

    // Deliver the original failure sealed before the completion was visible.
    append(
        &pending.harness,
        &pending.key,
        StreamWritePrecondition::At(head),
        pending.store.uncommitted.get().unwrap().clone(),
    )
    .await;
    let after = pending.evidence().await;
    assert_eq!(after.assistant_outcome(id), Some(AssistantOutcome::Completed));
    assert!(after.has_outcome_anomaly(id));
    assert_eq!(after.pending_turn_starts().count(), 0);
    assert!(matches!(
        pending.record(&writer, Fail(&failure)).await,
        Err(SessionError::AssistantMessageConflict)
    ));
    assert_eq!(pending.appends(), 2);
    assert_eq!(pending.harness.child_events().await.len(), 6);
}

#[tokio::test]
async fn unbound_failure_blocks_the_turn_without_establishing_an_outcome() {
    let pending = Pending::new(0).await;
    let before = pending.evidence().await;
    let failure = wire::AssistantMessageFailed::decode_from_slice(&pending.failure().encode_to_vec()).unwrap();
    // A valid Session envelope with an event ID unrelated to the issuing attempt.
    let event = pending.harness.fact(&pending.key, command_id(), 0, &failure).await;
    append(
        &pending.harness,
        &pending.key,
        StreamWritePrecondition::At(before.position()),
        vec![event],
    )
    .await;
    let after = pending.evidence().await;
    let id = &pending.start.message_id;
    assert!(after.assistant_outcome(id).is_none());
    assert!(after.has_outcome_anomaly(id));
    assert_eq!(after.attempt_bound_turn_starts().count(), 1);
    assert_eq!(after.pending_turn_starts().count(), 0);
    assert!(matches!(
        pending
            .record(&outcome_writer(), Complete(&pending.completion().encode_to_vec()))
            .await,
        Err(SessionError::AssistantMessageConflict)
    ));
    assert_eq!(pending.appends(), 0);
}
