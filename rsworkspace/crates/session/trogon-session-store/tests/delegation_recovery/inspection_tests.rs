use super::*;
use trogon_decider_runtime::StreamPosition;
use trogon_session_store::{SessionError, SessionInspectionState};

pub(super) enum HeadChange {
    Missing,
    MissingFor(SessionKey),
    Replaced,
    Retired,
}

pub(super) struct StaleHead<'a> {
    pub(super) harness: &'a Harness,
    pub(super) change: HeadChange,
}

impl StreamRead<SessionKey> for StaleHead<'_> {
    type Error = <NativeStore as StreamRead<SessionKey>>::Error;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, SessionKey>,
    ) -> Result<trogon_decider_runtime::ReadStreamResponse, Self::Error> {
        self.harness.store.read_stream(request).await
    }

    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, SessionKey>,
        maximum: u64,
    ) -> Result<trogon_decider_runtime::ReadStreamResponse, Self::Error> {
        let reconfirm = matches!(request.from, ReadFrom::Position(_));
        if let HeadChange::MissingFor(key) = &self.change
            && request.stream_id != key
        {
            return self.harness.store.read_stream_bounded(request, maximum).await;
        }
        if reconfirm && matches!(self.change, HeadChange::Retired) {
            self.harness
                .append_lifecycle_fact(request.stream_id, &lifecycle_history_tests::ended("moving", "first"))
                .await;
            return self.harness.store.read_stream_bounded(request, maximum).await;
        }
        let mut response = self.harness.store.read_stream_bounded(request, maximum).await?;
        if reconfirm {
            let advanced = response
                .current_position
                .and_then(|position| StreamPosition::try_new(u64::from(position) + 1).ok())
                .unwrap_or_else(|| StreamPosition::try_new(2).unwrap());
            if matches!(self.change, HeadChange::Replaced) {
                response.events[0].event.content.push(0);
            } else {
                response.events.clear();
            }
            response.current_position = Some(advanced);
        }
        Ok(response)
    }
}

#[tokio::test]
async fn inspect_session_reports_lifecycle_phases_without_exposing_plan_or_evidence() {
    let harness = Harness::new().await;
    let key = key("inspect");
    let session = started("inspect", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap().clone();
    let runtime = harness.runtime();

    assert!(
        runtime
            .inspect_session(&caller(), &key, &pinned)
            .await
            .unwrap()
            .is_none()
    );

    let created = harness.seed_session(&key, &session).await;
    let empty = runtime
        .inspect_session(&caller(), &key, &pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(empty.state(), SessionInspectionState::NoActiveAttempt);
    assert_eq!(empty.position(), created);
    assert!(empty.attempt_id().is_none());
    assert!(empty.attempt_number().is_none());
    assert!(empty.start_digest().is_none());

    let start = lifecycle_history_tests::attempt(&session, "first", 1, None);
    let start_original = start.encode_to_vec();
    let expected_digest: [u8; 32] = Sha256::digest(&start_original).into();
    harness.append_lifecycle_fact(&key, &start).await;
    let started = runtime
        .inspect_session(&caller(), &key, &pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(started.state(), SessionInspectionState::Started);
    assert_eq!(started.attempt_id(), Some("first"));
    assert_eq!(started.attempt_number(), Some(1));
    assert_eq!(started.start_digest(), Some(&expected_digest));

    harness
        .append_lifecycle_fact(&key, &lifecycle_history_tests::ready("inspect", "first"))
        .await;
    let ready = runtime
        .inspect_session(&caller(), &key, &pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ready.state(), SessionInspectionState::ReadyFactRecorded);
    assert_eq!(ready.attempt_id(), Some("first"));
    assert_eq!(ready.attempt_number(), Some(1));
    assert_eq!(ready.start_digest(), Some(&expected_digest));

    harness
        .append_lifecycle_fact(&key, &lifecycle_history_tests::ended("inspect", "first"))
        .await;
    let retired = runtime
        .inspect_session(&caller(), &key, &pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retired.state(), SessionInspectionState::Retired);
    assert_eq!(retired.attempt_id(), Some("first"));
    assert_eq!(retired.attempt_number(), Some(1));
    assert_eq!(retired.start_digest(), Some(&expected_digest));

    harness
        .append_lifecycle_fact(
            &key,
            &wire::SessionClosed {
                session_id: "inspect".to_owned(),
                ..Default::default()
            },
        )
        .await;
    let terminal = runtime
        .inspect_session(&caller(), &key, &pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(terminal.state(), SessionInspectionState::Terminal);
    assert_eq!(terminal.attempt_id(), Some("first"));
    assert_eq!(terminal.start_digest(), Some(&expected_digest));
}

#[tokio::test]
async fn inspect_session_refuses_plan_mismatch_and_withdrawal() {
    let harness = Harness::new().await;
    let key = key("mismatch");
    let session = started("mismatch", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap().clone();
    harness.seed_session(&key, &session).await;
    let runtime = harness.runtime();

    let other = plan(b"other plan").plan_digest.as_option().unwrap().clone();
    assert!(
        runtime
            .inspect_session(&caller(), &key, &other)
            .await
            .unwrap()
            .is_none()
    );

    harness.admission.withdrawn.send_replace(true);
    assert!(matches!(
        runtime.inspect_session(&caller(), &key, &pinned).await,
        Err(SessionError::Admission(_))
    ));
    harness.admission.withdrawn.send_replace(false);

    harness.admission.plan_withdrawn.send_replace(true);
    assert!(matches!(
        runtime.inspect_session(&caller(), &key, &pinned).await,
        Err(SessionError::Admission(_))
    ));
    harness.admission.plan_withdrawn.send_replace(false);

    harness.admission.deny_ready_plan.store(true, Ordering::SeqCst);
    assert!(matches!(
        runtime.inspect_session(&caller(), &key, &pinned).await,
        Err(SessionError::Admission(_))
    ));
    harness.admission.deny_ready_plan.store(false, Ordering::SeqCst);

    let ok = runtime
        .inspect_session(&caller(), &key, &pinned)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ok.state(), SessionInspectionState::NoActiveAttempt);
}

#[tokio::test]
async fn inspect_session_returns_none_when_the_head_changes_before_reconfirm() {
    let harness = Harness::new().await;
    let key = key("stale");
    let session = started("stale", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap().clone();
    harness.seed_session(&key, &session).await;

    let runtime = SessionRuntime::new(
        Arc::new(StaleHead {
            harness: &harness,
            change: HeadChange::Missing,
        }),
        Arc::clone(&harness.admission),
        Arc::clone(&harness.codec),
    );
    assert!(
        runtime
            .inspect_session(&caller(), &key, &pinned)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn ready_recheck_reports_progress_only_for_an_intact_prefix_and_rechecks_retirement() {
    let harness = Harness::new().await;
    let key = key("moving");
    let session = started("moving", b"original plan");
    let pinned = session.execution_plan.plan_digest.as_option().unwrap().clone();
    harness.seed_session(&key, &session).await;
    harness
        .append_lifecycle_fact(&key, &lifecycle_history_tests::attempt(&session, "first", 1, None))
        .await;
    harness
        .append_lifecycle_fact(&key, &lifecycle_history_tests::ready("moving", "first"))
        .await;
    let runtime = |change| {
        SessionRuntime::new(
            Arc::new(StaleHead {
                harness: &harness,
                change,
            }),
            Arc::clone(&harness.admission),
            Arc::clone(&harness.codec),
        )
    };
    for change in [HeadChange::Missing, HeadChange::Replaced] {
        assert!(matches!(
            runtime(change)
                .authorize_ready_evidence_leased(&caller(), &key, "first", &pinned)
                .await,
            Ok(None)
        ));
    }

    // End the actual attempt after authenticated replay but before the
    // bounded reread. No reader may use the earlier Ready evidence.
    let retiring = runtime(HeadChange::Retired);
    assert!(matches!(
        retiring
            .authorize_ready_evidence_leased(&caller(), &key, "first", &pinned)
            .await,
        Err(SessionError::ConcurrentProgress)
    ));
    assert!(matches!(
        retiring
            .authorize_ready_evidence_leased(&caller(), &key, "first", &pinned)
            .await,
        Ok(None)
    ));
}
