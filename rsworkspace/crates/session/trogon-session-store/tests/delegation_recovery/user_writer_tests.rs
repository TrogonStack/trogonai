use super::assistant_starts_tests::{append, replacement};
use super::assistant_writer_tests::seed_ready;
use super::*;
use trogon_session_store::{SessionError, UserMessageAdmission, UserMessageAuthority};
use wire::content_block::Kind;

impl UserMessageAuthority for FixtureAdmission {
    async fn authorize_user_message(
        &self,
        material: UserMessageAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, Self::Error> {
        assert_eq!(material.identity, material.key.session_id());
        assert_eq!(material.command.session_id, material.key.session_id());
        assert_eq!(
            &wire::RecordUserMessage::decode_from_slice(material.original_command).unwrap(),
            material.command
        );
        let ready = material.attempt.ready.unwrap();
        assert_eq!(ready.session_id, material.key.session_id());
        assert_eq!(
            ready.execution_attempt_id,
            material.attempt.started.execution_attempt_id
        );
        if material.caller != &writer() {
            return Err(FixturePolicyError);
        }
        Ok(FixtureLease::new(self, false))
    }
}

fn writer() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("service", "prompt-writer").unwrap()
}

const PROMPT: &str = "  café\n";

fn prompt(turn: &str) -> wire::RecordUserMessage {
    wire::RecordUserMessage {
        session_id: "child".into(),
        turn_id: turn.into(),
        message: wire::CanonicalMessage {
            message_id: Uuid::new_v4().to_string(),
            role: wire::MessageRole::MESSAGE_ROLE_USER.into(),
            content: vec![wire::ContentBlock {
                kind: Some(Kind::Text(PROMPT.into())),
                ..Default::default()
            }],
            created_at: buffa_types::google::protobuf::Timestamp {
                seconds: 8,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
        .into(),
    }
}

#[tokio::test]
async fn user_message_recovers_lost_ack_and_only_exact_retries_return_the_prompt_receipt() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap();
    seed_ready(&harness, &key, &session).await;
    let (runtime, store) = harness.fault_runtime(1);
    let command = prompt("turn-one");
    let original = command.encode_to_vec();
    let position = runtime
        .record_user_message(&writer(), &key, "attempt-one", pinned, &original)
        .await
        .unwrap();
    let evidence = runtime
        .authorize_ready_evidence(&caller(), &key, "attempt-one", pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(position, evidence.position());
    assert_eq!(
        evidence.prompt_digest("turn-one"),
        Some(Sha256::digest(PROMPT.as_bytes()).into())
    );
    assert_eq!(evidence.prompt_digest("turn-two"), None);
    let retry = runtime
        .record_user_message(&writer(), &key, "attempt-one", pinned, &original)
        .await
        .unwrap();
    assert_eq!(position, retry);

    let mut changed = command.clone();
    changed.message.get_or_insert_default().content[0].kind = Some(Kind::Text("other".into()));
    let mut moved = command;
    moved.turn_id = "turn-two".into();
    for conflict in [changed, moved, prompt("turn-one")] {
        assert!(matches!(
            runtime
                .record_user_message(&writer(), &key, "attempt-one", pinned, &conflict.encode_to_vec())
                .await,
            Err(SessionError::UserMessageConflict)
        ));
    }
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);
    assert_eq!(harness.child_events().await.len(), 4);
}

#[tokio::test]
async fn assistant_writer_cannot_record_or_retry_a_user_prompt() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap();
    seed_ready(&harness, &key, &session).await;
    let (runtime, store) = harness.fault_runtime(0);
    let original = prompt("turn-one").encode_to_vec();
    assert!(
        runtime
            .authorize_ready_evidence(&caller(), &key, "attempt-one", pinned)
            .await
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        runtime
            .record_user_message(&caller(), &key, "attempt-one", pinned, &original)
            .await,
        Err(SessionError::Admission(_))
    ));
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 0);
    runtime
        .record_user_message(&writer(), &key, "attempt-one", pinned, &original)
        .await
        .unwrap();
    assert!(matches!(
        runtime
            .record_user_message(&caller(), &key, "attempt-one", pinned, &original)
            .await,
        Err(SessionError::Admission(_))
    ));
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn malformed_user_message_is_rejected_before_append() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap();
    seed_ready(&harness, &key, &session).await;
    let (runtime, store) = harness.fault_runtime(0);
    type Mutation = fn(&mut wire::CanonicalMessage);
    let cases: &[(&str, Mutation)] = &[
        ("wrong role", |m| {
            m.role = wire::MessageRole::MESSAGE_ROLE_ASSISTANT.into()
        }),
        ("nil UUID", |m| m.message_id = Uuid::nil().to_string()),
        ("noncanonical UUID", |m| {
            m.message_id = Uuid::new_v4().simple().to_string()
        }),
        ("missing time", |m| m.created_at = Default::default()),
        ("invalid time", |m| {
            m.created_at.get_or_insert_default().nanos = 1_000_000_000
        }),
        ("missing content", |m| m.content.clear()),
        ("multiple blocks", |m| m.content.push(m.content[0].clone())),
        ("empty text", |m| m.content[0].kind = Some(Kind::Text(String::new()))),
        ("non-text", |m| {
            m.content[0].kind = Some(Kind::RedactedThinking(vec![1]))
        }),
        ("citation", |m| {
            m.content[0].citations.push(wire::Citation {
                span: wire::TextSpan { start: 2, end: 3 }.into(),
                source: wire::CitedUrl {
                    url: "https://example.test/".into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            })
        }),
        ("model", |m| m.model = Some("openai/fixture".into())),
        ("usage", |m| {
            m.usage = wire::TokenUsage::default().with_input_tokens(1).into()
        }),
    ];
    for (case, mutate) in cases {
        let mut command = prompt("turn-one");
        mutate(command.message.get_or_insert_default());
        assert!(
            matches!(
                runtime
                    .record_user_message(&writer(), &key, "attempt-one", pinned, &command.encode_to_vec())
                    .await,
                Err(SessionError::MalformedWire)
            ),
            "{case}"
        );
    }
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn delayed_user_message_cannot_supply_the_replacement_attempts_prompt() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap();
    let next = seed_ready(&harness, &key, &session).await;
    let (runtime, store) = harness.fault_runtime(2);
    let original = prompt("turn-one").encode_to_vec();
    assert!(matches!(
        runtime
            .record_user_message(&writer(), &key, "attempt-one", pinned, &original)
            .await,
        Err(SessionError::AppendUnknown)
    ));
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);
    let (first, ready) = first_attempt(&session);
    let (ended, second, second_ready) = replacement(&first, ready);
    let next = append(
        &harness,
        &key,
        next,
        vec![
            harness.fact(&key, command_id(), 0, &ended).await,
            harness.fact(&key, command_id(), 0, &second).await,
            harness.fact(&key, command_id(), 0, &second_ready).await,
        ],
    )
    .await;
    append(&harness, &key, next, store.uncommitted.get().unwrap().clone()).await;
    let attempt = &second.execution_attempt_id;
    let evidence = runtime
        .authorize_ready_evidence(&caller(), &key, attempt, pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.prompt_digest("turn-one"), None);
    assert!(matches!(
        runtime
            .record_user_message(&writer(), &key, attempt, pinned, &original)
            .await,
        Err(SessionError::UserMessageConflict)
    ));
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);
    runtime
        .record_user_message(&writer(), &key, attempt, pinned, &prompt("turn-two").encode_to_vec())
        .await
        .unwrap();
    let evidence = runtime
        .authorize_ready_evidence(&caller(), &key, attempt, pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.prompt_digest("turn-one"), None);
    assert_eq!(
        evidence.prompt_digest("turn-two"),
        Some(Sha256::digest(PROMPT.as_bytes()).into())
    );
}

#[tokio::test]
async fn two_distinct_prompts_for_one_turn_leave_no_unique_digest_even_with_identical_text() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap();
    seed_ready(&harness, &key, &session).await;
    let (runtime, store) = harness.fault_runtime(2);
    let delayed = prompt("turn-one").encode_to_vec();
    assert!(matches!(
        runtime
            .record_user_message(&writer(), &key, "attempt-one", pinned, &delayed)
            .await,
        Err(SessionError::AppendUnknown)
    ));
    let current = prompt("turn-one").encode_to_vec();
    let head = runtime
        .record_user_message(&writer(), &key, "attempt-one", pinned, &current)
        .await
        .unwrap();
    append(
        &harness,
        &key,
        StreamWritePrecondition::At(head),
        store.uncommitted.get().unwrap().clone(),
    )
    .await;
    let evidence = runtime
        .authorize_ready_evidence(&caller(), &key, "attempt-one", pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.prompt_digest("turn-one"), None);
    for retry in [delayed, current] {
        assert!(matches!(
            runtime
                .record_user_message(&writer(), &key, "attempt-one", pinned, &retry)
                .await,
            Err(SessionError::UserMessageConflict)
        ));
    }
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 2);
    assert_eq!(harness.child_events().await.len(), 5);
}
