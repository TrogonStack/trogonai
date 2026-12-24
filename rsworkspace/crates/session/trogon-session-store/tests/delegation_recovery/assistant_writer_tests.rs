use super::assistant_starts_tests::{append, replacement};
use super::*;
use trogon_session_store::{AssistantStartAdmission, AssistantStartAuthority, SessionError};

impl AssistantStartAuthority for FixtureAdmission {
    async fn authorize_assistant_start(
        &self,
        material: AssistantStartAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, Self::Error> {
        assert_eq!(material.identity, material.key.session_id());
        assert_eq!(material.command.session_id, material.key.session_id());
        assert_eq!(
            &wire::StartAssistantMessage::decode_from_slice(material.original_command).unwrap(),
            material.command
        );
        let ready = material.attempt.ready.unwrap();
        assert_eq!(ready.session_id, material.key.session_id());
        assert_eq!(
            ready.execution_attempt_id,
            material.attempt.started.execution_attempt_id
        );
        if material.caller != &caller() {
            return Err(FixturePolicyError);
        }
        Ok(FixtureLease::new(self, false))
    }
}

pub(super) fn command() -> wire::StartAssistantMessage {
    wire::StartAssistantMessage {
        session_id: "child".into(),
        message_id: Uuid::new_v4().to_string(),
        turn_id: "turn-one".into(),
        model: "openai/fixture".into(),
        settings: wire::ModelSettings {
            temperature: Some(0.0),
            ..Default::default()
        }
        .into(),
    }
}

pub(super) async fn seed_ready(
    harness: &Harness,
    key: &SessionKey,
    session: &wire::SessionStarted,
) -> StreamWritePrecondition {
    let (attempt, ready) = first_attempt(session);
    append(
        harness,
        key,
        StreamWritePrecondition::NoStream,
        vec![
            harness.fact(key, command_id(), 0, session).await,
            harness.fact(key, command_id(), 0, &attempt).await,
            harness.fact(key, command_id(), 0, &ready).await,
        ],
    )
    .await
}

#[tokio::test]
async fn assistant_start_recovers_lost_ack_and_retries_without_another_append() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap();
    seed_ready(&harness, &key, &session).await;
    let (runtime, store) = harness.fault_runtime(1);
    let start = command();
    let original = start.encode_to_vec();
    let position = runtime
        .start_assistant_message(&caller(), &key, "attempt-one", pinned, &original)
        .await
        .unwrap();
    let evidence = runtime
        .authorize_ready_evidence(&caller(), &key, "attempt-one", pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(position, evidence.position());
    let messages = evidence.attempt_bound_turn_starts().collect::<Vec<_>>();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].message_id, start.message_id);
    assert_eq!(messages[0].model, start.model);
    assert_eq!(messages[0].turn_id, start.turn_id);
    assert_eq!(messages[0].settings, start.settings);

    let retry = runtime
        .start_assistant_message(&caller(), &key, "attempt-one", pinned, &original)
        .await
        .unwrap();
    assert_eq!(position, retry);
    // The same decoded fields with different original bytes are not an exact retry.
    let mut reordered = original.clone();
    let session_field = b"\x0a\x05child";
    assert!(reordered.starts_with(session_field));
    reordered.rotate_left(session_field.len());
    assert_eq!(
        wire::StartAssistantMessage::decode_from_slice(&reordered).unwrap(),
        start
    );
    let mut changed_model = start.clone();
    changed_model.model = "openai/other".into();
    let mut changed_settings = start;
    changed_settings.settings = Default::default();
    let new_message_same_turn = command();
    for changed in [
        reordered,
        changed_model.encode_to_vec(),
        changed_settings.encode_to_vec(),
        new_message_same_turn.encode_to_vec(),
    ] {
        assert!(matches!(
            runtime
                .start_assistant_message(&caller(), &key, "attempt-one", pinned, &changed)
                .await,
            Err(SessionError::AssistantMessageConflict)
        ));
    }
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);
    assert_eq!(harness.child_events().await.len(), 4);
}

#[tokio::test]
async fn ready_reader_cannot_start_or_replay_an_assistant_message_without_writer_authority() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap();
    seed_ready(&harness, &key, &session).await;
    let (runtime, store) = harness.fault_runtime(0);
    let reader = SubjectPrincipal::from_tokens("service", "reader").unwrap();
    let original = command().encode_to_vec();
    assert!(
        runtime
            .authorize_ready_evidence(&reader, &key, "attempt-one", pinned)
            .await
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        runtime
            .start_assistant_message(&reader, &key, "attempt-one", pinned, &original)
            .await,
        Err(SessionError::Admission(_))
    ));
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 0);
    runtime
        .start_assistant_message(&caller(), &key, "attempt-one", pinned, &original)
        .await
        .unwrap();
    assert!(matches!(
        runtime
            .start_assistant_message(&reader, &key, "attempt-one", pinned, &original)
            .await,
        Err(SessionError::Admission(_))
    ));
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn delayed_assistant_start_after_replacement_does_not_prove_the_current_attempt() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap();
    let next = seed_ready(&harness, &key, &session).await;
    let (runtime, store) = harness.fault_runtime(2);
    let start = command();
    let original = start.encode_to_vec();
    assert!(matches!(
        runtime
            .start_assistant_message(&caller(), &key, "attempt-one", pinned, &original)
            .await,
        Err(SessionError::AppendUnknown)
    ));
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);
    assert_eq!(harness.child_events().await.len(), 3);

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
    // The exact sealed event arrives after the replacement has reached Ready.
    append(&harness, &key, next, store.uncommitted.get().unwrap().clone()).await;
    let evidence = runtime
        .authorize_ready_evidence(&caller(), &key, &second.execution_attempt_id, pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.new_turn_starts().len(), 1);
    assert_eq!(evidence.new_turn_starts()[0].message_id, start.message_id);
    assert!(evidence.attempt_bound_turn_starts().next().is_none());
    assert!(matches!(
        runtime
            .start_assistant_message(&caller(), &key, &second.execution_attempt_id, pinned, &original)
            .await,
        Err(SessionError::AssistantMessageConflict)
    ));
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);

    let mut fresh = command();
    fresh.turn_id = "turn-two".into();
    runtime
        .start_assistant_message(
            &caller(),
            &key,
            &second.execution_attempt_id,
            pinned,
            &fresh.encode_to_vec(),
        )
        .await
        .unwrap();
    let evidence = runtime
        .authorize_ready_evidence(&caller(), &key, &second.execution_attempt_id, pinned)
        .await
        .unwrap()
        .unwrap();
    let mut bound = evidence.attempt_bound_turn_starts();
    assert_eq!(bound.next().unwrap().message_id, fresh.message_id);
    assert!(bound.next().is_none());
}

// Replay a second physical delivery outside the transport dedup window.
struct Replay(trogon_decider_runtime::ReadStreamResponse);

impl StreamRead<SessionKey> for Replay {
    type Error = std::convert::Infallible;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, SessionKey>,
    ) -> Result<trogon_decider_runtime::ReadStreamResponse, Self::Error> {
        let mut response = self.0.clone();
        if let ReadFrom::Position(position) = request.from {
            response.events.retain(|fact| fact.stream_position >= position);
        }
        Ok(response)
    }
}

#[tokio::test]
async fn repeated_event_id_requires_authenticated_identical_plaintext() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap();
    seed_ready(&harness, &key, &session).await;
    let mut start = command();
    harness
        .runtime()
        .start_assistant_message(&caller(), &key, "attempt-one", pinned, &start.encode_to_vec())
        .await
        .unwrap();
    let mut snapshot = harness
        .store
        .read_stream(ReadStreamRequest {
            stream_id: &key,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap();
    let first = snapshot.events.last().unwrap().clone();
    let mut repeated = first.clone();
    repeated.stream_position = trogon_decider_runtime::StreamPosition::try_new(5000).unwrap();
    snapshot.current_position = Some(repeated.stream_position);
    for mutation in 0..3 {
        if mutation == 1 {
            start.model = "openai/other".into();
        }
        let event = &mut repeated.event;
        event.content = harness
            .codec
            .seal(&key, event.id, &event.r#type, &start.encode_to_vec())
            .await
            .unwrap();
        assert_ne!(event.content, first.event.content);
        if mutation == 2 {
            event.content.clear();
        }
        let mut response = snapshot.clone();
        response.events.push(repeated.clone());
        let runtime = SessionRuntime::new(
            Arc::new(Replay(response)),
            harness.admission.clone(),
            harness.codec.clone(),
        );
        let result = runtime
            .authorize_ready_evidence(&caller(), &key, "attempt-one", pinned)
            .await;
        match mutation {
            0 => {
                let evidence = result.unwrap().unwrap();
                assert_eq!(evidence.position(), repeated.stream_position);
                assert_eq!(evidence.attempt_bound_turn_starts().count(), 1);
            }
            1 => assert!(matches!(result, Err(SessionError::AssistantMessageConflict))),
            _ => assert!(matches!(result, Err(SessionError::Authentication(_)))),
        }
    }
}
