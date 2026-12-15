use super::*;
use trogon_session_store::SessionError;

fn message(session: &str, id: &str) -> wire::AssistantMessageStarted {
    wire::AssistantMessageStarted {
        session_id: session.into(),
        turn_id: "turn-one".into(),
        message_id: id.into(),
        model: "openai/fixture".into(),
        ..Default::default()
    }
}

pub(super) async fn append(
    harness: &Harness,
    key: &SessionKey,
    precondition: StreamWritePrecondition,
    events: Vec<Event>,
) -> StreamWritePrecondition {
    let written = harness
        .store
        .append_stream(AppendStreamRequest {
            stream_id: key,
            stream_write_precondition: precondition,
            events,
        })
        .await
        .unwrap();
    StreamWritePrecondition::At(written.stream_position)
}

pub(super) fn replacement(
    first: &wire::ExecutionAttemptStarted,
    ready: wire::ExecutionAttemptReady,
) -> (
    wire::ExecutionAttemptEnded,
    wire::ExecutionAttemptStarted,
    wire::ExecutionAttemptReady,
) {
    let mut ended = wire::ExecutionAttemptEnded {
        session_id: first.session_id.clone(),
        execution_attempt_id: first.execution_attempt_id.clone(),
        outcome: wire::AttemptOutcome::ATTEMPT_OUTCOME_FAILED.into(),
        ..Default::default()
    };
    ended.ended_at.get_or_insert_default().seconds = 3;
    let mut second = wire::ExecutionAttemptStarted {
        execution_attempt_id: "attempt-two".into(),
        previous_attempt_id: Some(first.execution_attempt_id.clone()),
        attempt_number: 2,
        ..first.clone()
    };
    second.started_at.get_or_insert_default().seconds = 4;
    let mut second_ready = wire::ExecutionAttemptReady {
        execution_attempt_id: second.execution_attempt_id.clone(),
        ..ready
    };
    second_ready.ready_at.get_or_insert_default().seconds = 5;
    (ended, second, second_ready)
}

#[tokio::test]
async fn assistant_starts_require_ready_and_valid_unique_session_messages() {
    let harness = Harness::new().await;
    for session in [
        "wrong-session",
        "invalid-turn",
        "invalid-message",
        "empty-model",
        "duplicate",
        "before-ready",
    ] {
        let key = key(session);
        let parent = started(session, b"original parent plan");
        let pinned = parent.execution_plan.plan_digest.as_option().unwrap();
        let (attempt, ready) = first_attempt(&parent);
        let mut events = vec![
            harness.fact(&key, command_id(), 0, &parent).await,
            harness.fact(&key, command_id(), 0, &attempt).await,
            harness.fact(&key, command_id(), 0, &ready).await,
        ];
        let mut start = message(session, "message-one");
        match session {
            "wrong-session" => start.session_id = "other".into(),
            "invalid-turn" => start.turn_id = "bad.turn".into(),
            "invalid-message" => start.message_id = "bad.message".into(),
            "empty-model" => start.model.clear(),
            "duplicate" => {
                events.push(harness.fact(&key, command_id(), 0, &start).await);
                start.turn_id = "turn-two".into();
            }
            "before-ready" => {}
            _ => unreachable!(),
        }
        events.push(harness.fact(&key, command_id(), 0, &start).await);
        if session == "before-ready" {
            events.swap(2, 3);
        }
        append(&harness, &key, StreamWritePrecondition::NoStream, events).await;
        assert!(
            matches!(
                harness
                    .runtime()
                    .authorize_ready_evidence(&caller(), &key, &attempt.execution_attempt_id, pinned)
                    .await,
                Err(SessionError::UnsupportedHistory)
            ),
            "{session}"
        );
    }
}

#[tokio::test]
async fn ready_evidence_only_returns_assistant_starts_from_the_current_attempt() {
    let harness = Harness::new().await;
    let runtime = harness.runtime();
    let key = key("parent");
    let parent = started("parent", b"original parent plan");
    let pinned = parent.execution_plan.plan_digest.as_option().unwrap();
    let (first, ready) = first_attempt(&parent);
    let one = message("parent", "message-one");
    let two = message("parent", "message-two");
    let next = append(
        &harness,
        &key,
        StreamWritePrecondition::NoStream,
        vec![
            harness.fact(&key, command_id(), 0, &parent).await,
            harness.fact(&key, command_id(), 0, &first).await,
            harness.fact(&key, command_id(), 0, &ready).await,
            harness.fact(&key, command_id(), 0, &one).await,
            harness.fact(&key, command_id(), 0, &two).await,
        ],
    )
    .await;
    let evidence = runtime
        .authorize_ready_evidence(&caller(), &key, &first.execution_attempt_id, pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.new_turn_starts(), &[one.clone(), two]);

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
    assert!(
        runtime
            .authorize_ready_evidence(&caller(), &key, &first.execution_attempt_id, pinned)
            .await
            .unwrap()
            .is_none()
    );
    let evidence = runtime
        .authorize_ready_evidence(&caller(), &key, &second.execution_attempt_id, pinned)
        .await
        .unwrap()
        .unwrap();
    assert!(evidence.new_turn_starts().is_empty());

    // A new message on an earlier turn cannot restart that generation.
    let resumed = message("parent", "message-three");
    let mut fresh = message("parent", "message-four");
    fresh.turn_id = "turn-two".into();
    let next = append(
        &harness,
        &key,
        next,
        vec![
            harness.fact(&key, command_id(), 0, &resumed).await,
            harness.fact(&key, command_id(), 0, &fresh).await,
        ],
    )
    .await;
    let evidence = runtime
        .authorize_ready_evidence(&caller(), &key, &second.execution_attempt_id, pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.new_turn_starts(), &[fresh]);

    // Ending an attempt clears its evidence but does not free its message IDs.
    append(
        &harness,
        &key,
        next,
        vec![harness.fact(&key, command_id(), 0, &one).await],
    )
    .await;
    assert!(matches!(
        runtime
            .authorize_ready_evidence(&caller(), &key, &second.execution_attempt_id, pinned)
            .await,
        Err(SessionError::UnsupportedHistory)
    ));
}
