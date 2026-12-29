use super::*;
use trogon_session_store::{AttemptReadyAdmission, AttemptStartAdmission, ExecutionAttemptAuthority, SessionError};

impl ExecutionAttemptAuthority for FixtureAdmission {
    async fn authorize_attempt_start(
        &self,
        material: AttemptStartAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, Self::Error> {
        assert_eq!(material.identity, material.key.session_id());
        assert_eq!(material.command.session_id, material.key.session_id());
        assert_eq!(
            &wire::StartExecutionAttempt::decode_from_slice(material.original_command).unwrap(),
            material.command
        );
        if material.caller != &caller() {
            return Err(FixturePolicyError);
        }
        if self.deny_start.load(Ordering::SeqCst) {
            return Err(FixturePolicyError);
        }
        if self.block_start.load(Ordering::SeqCst) {
            self.start_entered.notify_one();
            std::future::pending::<()>().await;
        }
        Ok(FixtureLease::new(self, false))
    }

    async fn authorize_attempt_ready(
        &self,
        material: AttemptReadyAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, Self::Error> {
        assert_eq!(material.identity, material.key.session_id());
        assert_eq!(material.command.session_id, material.key.session_id());
        assert_eq!(
            &wire::MarkExecutionAttemptReady::decode_from_slice(material.original_command).unwrap(),
            material.command
        );
        assert_eq!(
            material.attempt.started.execution_attempt_id,
            material.command.execution_attempt_id
        );
        if let Some(ready) = material.attempt.ready {
            assert_eq!(ready.execution_attempt_id, material.command.execution_attempt_id);
        }
        if material.caller != &caller() {
            return Err(FixturePolicyError);
        }
        if self.deny_ready.load(Ordering::SeqCst) {
            return Err(FixturePolicyError);
        }
        if self.block_ready.load(Ordering::SeqCst) {
            self.ready_entered.notify_one();
            std::future::pending::<()>().await;
        }
        Ok(FixtureLease::new(self, false))
    }
}

fn reader() -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("service", "reader").unwrap()
}

fn timestamp(seconds: i64) -> buffa_types::google::protobuf::Timestamp {
    buffa_types::google::protobuf::Timestamp {
        seconds,
        nanos: 0,
        ..Default::default()
    }
}

fn start_command(
    session: &wire::SessionStarted,
    attempt: &str,
    number: u64,
    previous: Option<&str>,
) -> wire::StartExecutionAttempt {
    wire::StartExecutionAttempt {
        session_id: session.session_id.clone(),
        execution_attempt_id: attempt.to_owned(),
        session_execution_plan_digest: session.execution_plan.plan_digest.clone(),
        attempt_number: number,
        previous_attempt_id: previous.map(ToOwned::to_owned),
        authenticated_remote_subject: Some("supervisor".into()),
        isolation_placement: Some("fixture-placement".into()),
        started_at: timestamp(1).into(),
        host_artifact_ref: claim_check(b"fixture host").into(),
        ..Default::default()
    }
}

fn ready_command(session: &str, attempt: &str) -> wire::MarkExecutionAttemptReady {
    wire::MarkExecutionAttemptReady {
        session_id: session.to_owned(),
        execution_attempt_id: attempt.to_owned(),
        ready_at: timestamp(2).into(),
        ready_attestation_ref: claim_check(b"fixture ready").into(),
    }
}

fn ended(session: &str, attempt: &str) -> wire::ExecutionAttemptEnded {
    wire::ExecutionAttemptEnded {
        session_id: session.to_owned(),
        execution_attempt_id: attempt.to_owned(),
        outcome: wire::AttemptOutcome::ATTEMPT_OUTCOME_FAILED.into(),
        ended_at: timestamp(3).into(),
        ..Default::default()
    }
}

fn started_fact_plaintext(command: &[u8]) -> Vec<u8> {
    let command = wire::StartExecutionAttempt::decode_from_slice(command).unwrap();
    wire::ExecutionAttemptStarted {
        session_id: command.session_id,
        execution_attempt_id: command.execution_attempt_id,
        session_execution_plan_digest: command.session_execution_plan_digest,
        attempt_number: command.attempt_number,
        previous_attempt_id: command.previous_attempt_id,
        authenticated_remote_subject: command.authenticated_remote_subject,
        isolation_placement: command.isolation_placement,
        started_at: command.started_at,
        host_artifact_ref: command.host_artifact_ref,
        ..Default::default()
    }
    .encode_to_vec()
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn reorder_claim_check(value: &[u8]) -> Vec<u8> {
    let claim = claim_check(value).encode_to_vec();
    assert_eq!(claim[0], 0x0a);
    let locator_len = claim[1] as usize;
    let split = 2 + locator_len;
    let reordered = [&claim[split..], &claim[..split]].concat();
    assert_eq!(
        wire::ClaimCheck::decode_from_slice(&claim).unwrap(),
        wire::ClaimCheck::decode_from_slice(&reordered).unwrap()
    );
    reordered
}

#[tokio::test]
async fn start_maps_command_fields_into_started_plaintext_digest() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap().clone();
    harness.seed_session(&key, &session).await;

    let command = start_command(&session, "attempt-one", 1, None);
    let original = command.encode_to_vec();
    let expected_started = started_fact_plaintext(&original);
    assert_ne!(expected_started, original);
    assert_eq!(
        wire::ExecutionAttemptStarted::decode_from_slice(&expected_started)
            .unwrap()
            .session_id,
        "child"
    );
    assert_eq!(
        wire::ExecutionAttemptStarted::decode_from_slice(&expected_started)
            .unwrap()
            .authenticated_remote_subject
            .as_deref(),
        Some("supervisor")
    );
    assert_eq!(
        wire::ExecutionAttemptStarted::decode_from_slice(&expected_started)
            .unwrap()
            .previous_attempt_id,
        None
    );
    let expected_digest = digest(&expected_started);

    let runtime = harness.runtime();
    let (position, start_digest) = runtime
        .start_execution_attempt(&caller(), &key, &original)
        .await
        .unwrap();
    assert_eq!(start_digest, expected_digest);
    assert_eq!(harness.events(&key).await.len(), 2);
    let (kind, plaintext) = harness.open_last(&key).await;
    assert_eq!(kind, wire::ExecutionAttemptStarted::FULL_NAME);
    assert_eq!(plaintext, expected_started);

    let ready = ready_command("child", "attempt-one").encode_to_vec();
    let ready_position = runtime
        .mark_execution_attempt_ready(&caller(), &key, &ready)
        .await
        .unwrap();
    assert!(ready_position > position);
    let evidence = runtime
        .authorize_ready_evidence(&caller(), &key, "attempt-one", &pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.position(), ready_position);
    assert_eq!(evidence.start_digest(), &expected_digest);
    assert_eq!(evidence.host_artifact_digest(), &digest(b"fixture host"));
    assert_eq!(evidence.remote_subject(), Some("supervisor"));
    assert!(evidence.matches_attestation(b"fixture ready"));
}

#[tokio::test]
async fn identical_start_and_ready_retries_are_idempotent_without_another_append() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    harness.seed_session(&key, &session).await;
    let (runtime, store) = harness.fault_runtime(1);

    let start = start_command(&session, "attempt-one", 1, None);
    let original = start.encode_to_vec();
    let (position, digest_once) = runtime
        .start_execution_attempt(&caller(), &key, &original)
        .await
        .unwrap();
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);

    let mut reordered = original.clone();
    let session_field = b"\x0a\x05child";
    assert!(reordered.starts_with(session_field));
    reordered.rotate_left(session_field.len());
    assert_eq!(
        wire::StartExecutionAttempt::decode_from_slice(&reordered).unwrap(),
        start
    );
    assert_eq!(started_fact_plaintext(&reordered), started_fact_plaintext(&original));
    let (retry_position, retry_digest) = runtime
        .start_execution_attempt(&caller(), &key, &reordered)
        .await
        .unwrap();
    assert_eq!((retry_position, retry_digest), (position, digest_once));
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);
    assert_eq!(harness.events(&key).await.len(), 2);

    let ready = ready_command("child", "attempt-one").encode_to_vec();
    store.mode.store(1, Ordering::SeqCst);
    let ready_position = runtime
        .mark_execution_attempt_ready(&caller(), &key, &ready)
        .await
        .unwrap();
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 2);
    assert_eq!(
        runtime
            .mark_execution_attempt_ready(&caller(), &key, &ready)
            .await
            .unwrap(),
        ready_position
    );
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 2);
    assert_eq!(harness.events(&key).await.len(), 3);
}

#[tokio::test]
async fn conflicting_start_or_ready_commands_are_rejected() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    harness.seed_session(&key, &session).await;
    let runtime = harness.runtime();

    let start = start_command(&session, "attempt-one", 1, None);
    let original = start.encode_to_vec();
    runtime
        .start_execution_attempt(&caller(), &key, &original)
        .await
        .unwrap();
    let before = harness.events(&key).await.len();

    let mut changed_host = start.clone();
    changed_host.host_artifact_ref = claim_check(b"other host").into();
    let host = claim_check(b"fixture host").encode_to_vec();
    let mut nested_conflict = original.strip_suffix(host.as_slice()).unwrap().to_vec();
    nested_conflict.extend_from_slice(&reorder_claim_check(b"fixture host"));
    assert_eq!(
        wire::StartExecutionAttempt::decode_from_slice(&nested_conflict).unwrap(),
        start
    );
    let mut other_attempt = start.clone();
    other_attempt.execution_attempt_id = "attempt-two".into();
    for changed in [
        changed_host.encode_to_vec(),
        nested_conflict,
        other_attempt.encode_to_vec(),
    ] {
        assert!(matches!(
            runtime.start_execution_attempt(&caller(), &key, &changed).await,
            Err(SessionError::CreationConflict)
        ));
    }
    assert_eq!(harness.events(&key).await.len(), before);

    let ready = ready_command("child", "attempt-one");
    let ready_original = ready.encode_to_vec();
    runtime
        .mark_execution_attempt_ready(&caller(), &key, &ready_original)
        .await
        .unwrap();
    let before_ready = harness.events(&key).await.len();
    let mut changed_ready = ready.clone();
    changed_ready.ready_attestation_ref = claim_check(b"other ready").into();
    assert!(matches!(
        runtime
            .mark_execution_attempt_ready(&caller(), &key, &changed_ready.encode_to_vec())
            .await,
        Err(SessionError::CreationConflict)
    ));
    assert_eq!(harness.events(&key).await.len(), before_ready);
}

#[tokio::test]
async fn independent_owner_withdrawal_blocks_start_ready_and_identical_retries() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    harness.seed_session(&key, &session).await;
    let start = start_command(&session, "attempt-one", 1, None).encode_to_vec();

    harness.admission.block_start.store(true, Ordering::SeqCst);
    let runtime = harness.runtime();
    let task = tokio::spawn({
        let runtime = harness.runtime();
        let key = key.clone();
        let start = start.clone();
        async move { runtime.start_execution_attempt(&caller(), &key, &start).await }
    });
    harness.admission.start_entered.notified().await;
    harness.admission.withdrawn.send_replace(true);
    assert!(matches!(task.await.unwrap(), Err(SessionError::AuthorityWithdrawn)));
    assert_eq!(harness.events(&key).await.len(), 1);

    harness.admission.withdrawn.send_replace(false);
    harness.admission.block_start.store(false, Ordering::SeqCst);
    let (position, digest_once) = runtime.start_execution_attempt(&caller(), &key, &start).await.unwrap();

    harness.admission.withdrawn.send_replace(true);
    assert!(matches!(
        runtime.start_execution_attempt(&caller(), &key, &start).await,
        Err(SessionError::Admission(_))
    ));
    harness.admission.withdrawn.send_replace(false);
    assert_eq!(
        runtime.start_execution_attempt(&caller(), &key, &start).await.unwrap(),
        (position, digest_once)
    );

    let ready = ready_command("child", "attempt-one").encode_to_vec();
    harness.admission.block_ready.store(true, Ordering::SeqCst);
    let task = tokio::spawn({
        let runtime = harness.runtime();
        let key = key.clone();
        let ready = ready.clone();
        async move { runtime.mark_execution_attempt_ready(&caller(), &key, &ready).await }
    });
    harness.admission.ready_entered.notified().await;
    harness.admission.withdrawn.send_replace(true);
    assert!(matches!(task.await.unwrap(), Err(SessionError::AuthorityWithdrawn)));
    assert_eq!(harness.events(&key).await.len(), 2);

    harness.admission.withdrawn.send_replace(false);
    harness.admission.block_ready.store(false, Ordering::SeqCst);
    let ready_position = runtime
        .mark_execution_attempt_ready(&caller(), &key, &ready)
        .await
        .unwrap();
    harness.admission.withdrawn.send_replace(true);
    assert!(matches!(
        runtime.mark_execution_attempt_ready(&caller(), &key, &ready).await,
        Err(SessionError::Admission(_))
    ));
    harness.admission.withdrawn.send_replace(false);
    assert_eq!(
        runtime
            .mark_execution_attempt_ready(&caller(), &key, &ready)
            .await
            .unwrap(),
        ready_position
    );

    assert!(matches!(
        runtime.start_execution_attempt(&reader(), &key, &start).await,
        Err(SessionError::Admission(_))
    ));
}

#[tokio::test]
async fn ready_before_start_wrong_predecessor_and_ended_attempt_are_refused() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    let head = harness.seed_session(&key, &session).await;
    let runtime = harness.runtime();
    let ready = ready_command("child", "attempt-one").encode_to_vec();

    assert!(matches!(
        runtime.mark_execution_attempt_ready(&caller(), &key, &ready).await,
        Err(SessionError::SourceChanged)
    ));
    assert_eq!(harness.events(&key).await.len(), 1);

    let wrong_predecessor = start_command(&session, "attempt-one", 1, Some("missing")).encode_to_vec();
    assert!(matches!(
        runtime
            .start_execution_attempt(&caller(), &key, &wrong_predecessor)
            .await,
        Err(SessionError::UnsupportedHistory)
    ));
    assert_eq!(harness.events(&key).await.len(), 1);

    let start = start_command(&session, "attempt-one", 1, None).encode_to_vec();
    runtime.start_execution_attempt(&caller(), &key, &start).await.unwrap();
    let after_start = harness.events(&key).await.last().unwrap().stream_position;
    harness
        .append_at(
            &key,
            StreamWritePrecondition::At(after_start),
            vec![
                harness
                    .fact(&key, command_id(), 0, &ended("child", "attempt-one"))
                    .await,
            ],
        )
        .await;

    assert!(matches!(
        runtime.mark_execution_attempt_ready(&caller(), &key, &ready).await,
        Err(SessionError::SourceChanged)
    ));
    assert!(matches!(
        runtime.start_execution_attempt(&caller(), &key, &start).await,
        Err(SessionError::CreationConflict) | Err(SessionError::SourceChanged) | Err(SessionError::UnsupportedHistory)
    ));
    let wrong_next = start_command(&session, "attempt-two", 2, Some("wrong")).encode_to_vec();
    assert!(matches!(
        runtime.start_execution_attempt(&caller(), &key, &wrong_next).await,
        Err(SessionError::UnsupportedHistory)
    ));
    assert_eq!(harness.events(&key).await.len(), 3);
    assert_eq!(head.as_u64(), 1);
}

#[tokio::test]
async fn uncommitted_append_stays_uncertain() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    harness.seed_session(&key, &session).await;
    let start = start_command(&session, "attempt-one", 1, None).encode_to_vec();
    let (runtime, store) = harness.fault_runtime(2);
    assert!(matches!(
        runtime.start_execution_attempt(&caller(), &key, &start).await,
        Err(SessionError::AppendUnknown)
    ));
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);
    assert_eq!(harness.events(&key).await.len(), 1);
    assert_eq!(store.uncommitted.get().unwrap().len(), 1);
}

#[tokio::test]
async fn concurrent_identical_starts_observe_one_durable_attempt() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    harness.seed_session(&key, &session).await;
    let start = start_command(&session, "attempt-one", 1, None).encode_to_vec();
    let expected = digest(&started_fact_plaintext(&start));

    let actor = caller();
    let first = harness.runtime();
    let second = harness.runtime();
    let (left, right) = tokio::join!(
        first.start_execution_attempt(&actor, &key, &start),
        second.start_execution_attempt(&actor, &key, &start),
    );
    let left = left.unwrap();
    let right = right.unwrap();
    assert_eq!(left, right);
    assert_eq!(left.1, expected);
    assert_eq!(
        harness
            .events(&key)
            .await
            .iter()
            .filter(|fact| fact.event.r#type == wire::ExecutionAttemptStarted::FULL_NAME)
            .count(),
        1
    );

    let ready = ready_command("child", "attempt-one").encode_to_vec();
    let (left, right) = tokio::join!(
        first.mark_execution_attempt_ready(&actor, &key, &ready),
        second.mark_execution_attempt_ready(&actor, &key, &ready),
    );
    assert_eq!(left.unwrap(), right.unwrap());
    assert_eq!(
        harness
            .events(&key)
            .await
            .iter()
            .filter(|fact| fact.event.r#type == wire::ExecutionAttemptReady::FULL_NAME)
            .count(),
        1
    );
}

impl trogon_session_store::AttemptEndAuthority for FixtureAdmission {
    async fn authorize_attempt_end(
        &self,
        material: trogon_session_store::AttemptEndAdmission<'_, Self::PlanIdentity>,
    ) -> Result<Self::Lease, Self::Error> {
        if material.caller != &caller()
            || material.command.execution_attempt_id != material.attempt.started.execution_attempt_id
        {
            return Err(FixturePolicyError);
        }
        Ok(FixtureLease::new(self, false))
    }
}

#[tokio::test]
async fn end_reconciles_under_authority_and_fences_replacement() {
    let harness = Harness::new().await;
    let key = key("child");
    let session = started("child", b"original plan");
    harness.seed_session(&key, &session).await;
    let runtime = harness.runtime();
    let start = start_command(&session, "first", 1, None).encode_to_vec();
    runtime.start_execution_attempt(&caller(), &key, &start).await.unwrap();
    let ready = ready_command("child", "first").encode_to_vec();
    runtime
        .mark_execution_attempt_ready(&caller(), &key, &ready)
        .await
        .unwrap();
    let mut end = wire::EndExecutionAttempt {
        session_id: "child".into(),
        execution_attempt_id: "first".into(),
        ended_at: timestamp(3).into(),
        ..Default::default()
    };
    assert!(
        runtime
            .end_execution_attempt(&caller(), &key, &end.encode_to_vec())
            .await
            .is_err()
    );
    end.outcome = wire::AttemptOutcome::ATTEMPT_OUTCOME_TERMINATED.into();
    let original = end.encode_to_vec();
    assert!(matches!(
        runtime.end_execution_attempt(&reader(), &key, &original).await,
        Err(SessionError::Admission(_))
    ));
    let (fault, store) = harness.fault_runtime(1);
    let position = fault.end_execution_attempt(&caller(), &key, &original).await.unwrap();
    assert_eq!(
        fault.end_execution_attempt(&caller(), &key, &original).await.unwrap(),
        position
    );
    assert_eq!(store.child_appends.load(Ordering::SeqCst), 1);
    assert!(matches!(
        runtime.end_execution_attempt(&reader(), &key, &original).await,
        Err(SessionError::Admission(_))
    ));
    end.outcome = wire::AttemptOutcome::ATTEMPT_OUTCOME_FAILED.into();
    assert!(matches!(
        runtime
            .end_execution_attempt(&caller(), &key, &end.encode_to_vec())
            .await,
        Err(SessionError::CreationConflict)
    ));
    assert!(
        runtime
            .authorize_ready_evidence(&caller(), &key, "first", &session.execution_plan.plan_digest)
            .await
            .unwrap()
            .is_none()
    );
    let duplicate = start_command(&session, "first", 2, Some("first")).encode_to_vec();
    assert!(
        runtime
            .start_execution_attempt(&caller(), &key, &duplicate)
            .await
            .is_err()
    );
    let second = start_command(&session, "second", 2, Some("first")).encode_to_vec();
    runtime.start_execution_attempt(&caller(), &key, &second).await.unwrap();
    assert!(matches!(
        runtime.end_execution_attempt(&caller(), &key, &original).await,
        Err(SessionError::SourceChanged)
    ));
    assert!(matches!(
        runtime.mark_execution_attempt_ready(&caller(), &key, &ready).await,
        Err(SessionError::SourceChanged)
    ));
    let next = ready_command("child", "second").encode_to_vec();
    runtime
        .mark_execution_attempt_ready(&caller(), &key, &next)
        .await
        .unwrap();
    assert_eq!(harness.events(&key).await.len(), 6);
}
