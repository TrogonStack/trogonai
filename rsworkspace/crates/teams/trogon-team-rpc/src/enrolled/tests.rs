use std::num::NonZeroU32;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use trogon_peer::{MessageId, PeerId};
use trogon_team_nats::TrustedTeamSessionRuntime;
use trogonai_proto::peers::v1alpha1::{AttachmentRef, EnrollRequest, EnrollResponse, PeerAttachment};

use super::{
    PeerAttachmentRpc, TrustedPeerRun, TrustedPeerRunError, enroll_and_run, enroll_request, finish, require_attachment,
};

fn mapping() -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: "installation-quinn".into(),
        native_session_id: "session-quinn".into(),
        caller_id: "quinn".into(),
        collaboration_ref: "checkout".into(),
    }
}

#[allow(clippy::expect_used, reason = "the fixed fixture must be a valid runtime mapping")]
fn run() -> TrustedPeerRun {
    TrustedPeerRun::new(mapping(), "checkout_lead", NonZeroU32::MIN).expect("valid run")
}

#[test]
fn one_shot_requires_one_turn_and_a_dedicated_stream_namespace() {
    assert_eq!(run().check_one_shot(), Ok(()));
    for (prefix, turns) in [("checkout.lead", 1), ("CHECKOUT_LEAD", 1), ("checkout_lead", 2)] {
        let budget = NonZeroU32::new(turns).unwrap_or(NonZeroU32::MIN);
        let result = TrustedPeerRun::new(mapping(), prefix, budget).and_then(|run| run.check_one_shot());
        assert_eq!(result, Err(TrustedPeerRunError::Assignment));
    }
}

fn peer_id() -> String {
    run().identity.peer_id().to_string()
}

fn attachment(connector_id: &str) -> AttachmentRef {
    AttachmentRef {
        peer_id: Some(peer_id()),
        connector_id: Some(connector_id.into()),
        generation: Some(1),
    }
}

fn enrolled(attachment: AttachmentRef) -> EnrollResponse {
    EnrollResponse {
        peer_id: attachment.peer_id.clone(),
        attachment: PeerAttachment {
            attachment_ref: attachment.into(),
            ..Default::default()
        }
        .into(),
    }
}

fn request_with_connector(connector_id: &str) -> EnrollRequest {
    EnrollRequest {
        installation_id: Some("installation-quinn".into()),
        native_session_id: Some("session-quinn".into()),
        collaboration_ref: Some("checkout".into()),
        connector_id: Some(connector_id.into()),
        display_name: Some("quinn".into()),
    }
}

#[derive(Clone)]
enum EnrollScript {
    Match,
    Deny(TrustedPeerRunError),
    Response(EnrollResponse),
    MismatchedTopLevelPeerId,
    ZeroGeneration,
    WrongConnector,
}

struct ScriptedPeer {
    enroll: Mutex<EnrollScript>,
    detach: Mutex<Result<(), TrustedPeerRunError>>,
    recorded: Mutex<Vec<&'static str>>,
    last_enroll: Mutex<Option<EnrollRequest>>,
    last_detach: Mutex<Option<AttachmentRef>>,
}

impl Default for ScriptedPeer {
    fn default() -> Self {
        Self {
            enroll: Mutex::new(EnrollScript::Match),
            detach: Mutex::new(Ok(())),
            recorded: Mutex::default(),
            last_enroll: Mutex::default(),
            last_detach: Mutex::default(),
        }
    }
}

#[async_trait]
impl PeerAttachmentRpc for ScriptedPeer {
    async fn enroll(&self, request: &EnrollRequest) -> Result<EnrollResponse, TrustedPeerRunError> {
        *self
            .last_enroll
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(request.clone());
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push("enroll");
        let connector = request.connector_id.as_deref().unwrap_or_default();
        match self
            .enroll
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            EnrollScript::Match => Ok(enrolled(attachment(connector))),
            EnrollScript::Deny(error) => Err(error),
            EnrollScript::Response(response) => Ok(response),
            EnrollScript::MismatchedTopLevelPeerId => Ok(EnrollResponse {
                peer_id: Some("b".repeat(64)),
                attachment: PeerAttachment {
                    attachment_ref: attachment(connector).into(),
                    ..Default::default()
                }
                .into(),
            }),
            EnrollScript::ZeroGeneration => Ok(enrolled(AttachmentRef {
                peer_id: Some(peer_id()),
                connector_id: Some(connector.into()),
                generation: Some(0),
            })),
            EnrollScript::WrongConnector => Ok(enrolled(attachment("wrong-connector"))),
        }
    }

    async fn detach(&self, observed: &AttachmentRef) -> Result<(), TrustedPeerRunError> {
        *self
            .last_detach
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(observed.clone());
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push("detach");
        *self.detach.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[test]
fn trusted_run_rejects_incomplete_mapping_and_bind_targets() {
    let mut invalid = mapping();
    invalid.installation_id = "wrong.installation".into();
    assert_eq!(
        TrustedPeerRun::new(invalid, "checkout_lead", NonZeroU32::MIN).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    let mut incomplete = mapping();
    incomplete.native_session_id.clear();
    assert_eq!(
        TrustedPeerRun::new(incomplete, "checkout_lead", NonZeroU32::MIN).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    assert_eq!(
        TrustedPeerRun::new(mapping(), "", NonZeroU32::MIN).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    assert_eq!(
        TrustedPeerRun::new(mapping(), "bad prefix", NonZeroU32::MIN).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    let mut invalid_session = mapping();
    invalid_session.native_session_id = "bad session".into();
    assert_eq!(
        TrustedPeerRun::new(invalid_session, "checkout_lead", NonZeroU32::MIN).err(),
        Some(TrustedPeerRunError::Assignment)
    );
    assert!(TrustedPeerRun::new(mapping(), "checkout_lead", NonZeroU32::MIN).is_ok());
}

#[test]
fn enroll_request_comes_only_from_the_trusted_mapping() {
    let request = enroll_request(&run());
    assert_eq!(request.installation_id.as_deref(), Some("installation-quinn"));
    assert_eq!(request.native_session_id.as_deref(), Some("session-quinn"));
    assert_eq!(request.collaboration_ref.as_deref(), Some("checkout"));
    assert_eq!(request.display_name.as_deref(), Some("quinn"));
    assert!(request.connector_id.as_deref().is_some_and(|id| !id.is_empty()));
    let mut empty = mapping();
    empty.caller_id.clear();
    assert_eq!(
        TrustedPeerRun::new(empty, "checkout_lead", NonZeroU32::MIN).err(),
        Some(TrustedPeerRunError::Assignment)
    );
}

#[test]
fn missing_or_mismatched_attachment_is_refused() {
    let run = run();
    let expected = run.identity.peer_id();
    let request = request_with_connector("connector-1");
    assert_eq!(
        require_attachment(expected, &request, &EnrollResponse::default()),
        Err(TrustedPeerRunError::Attachment)
    );
    assert_eq!(
        require_attachment(
            expected,
            &request,
            &enrolled(AttachmentRef {
                peer_id: Some(peer_id()),
                connector_id: Some("connector-1".into()),
                generation: Some(0),
            })
        ),
        Err(TrustedPeerRunError::Attachment)
    );
    assert_eq!(
        require_attachment(
            expected,
            &request,
            &enrolled(AttachmentRef {
                peer_id: Some(String::new()),
                connector_id: Some("connector-1".into()),
                generation: Some(1),
            })
        ),
        Err(TrustedPeerRunError::Attachment)
    );
    assert_eq!(
        require_attachment(
            expected,
            &request,
            &enrolled(AttachmentRef {
                peer_id: Some(peer_id()),
                connector_id: Some("other-connector".into()),
                generation: Some(1),
            })
        ),
        Err(TrustedPeerRunError::Attachment)
    );
    let mismatched_top_level = EnrollResponse {
        peer_id: Some("b".repeat(64)),
        attachment: PeerAttachment {
            attachment_ref: attachment("connector-1").into(),
            ..Default::default()
        }
        .into(),
    };
    assert_eq!(
        require_attachment(expected, &request, &mismatched_top_level),
        Err(TrustedPeerRunError::Attachment)
    );
    assert_eq!(
        require_attachment(expected, &request, &enrolled(attachment("connector-1"))),
        Ok(attachment("connector-1"))
    );
}

#[test]
fn detach_failure_takes_precedence_over_run_outcome() {
    assert_eq!(finish(Ok(()), Ok(())), Ok(()));
    assert_eq!(
        finish(Err(TrustedPeerRunError::Run), Ok(())),
        Err(TrustedPeerRunError::Run)
    );
    assert_eq!(
        finish(Ok(()), Err(TrustedPeerRunError::Detach)),
        Err(TrustedPeerRunError::Detach)
    );
    assert_eq!(
        finish(Err(TrustedPeerRunError::Run), Err(TrustedPeerRunError::Detach)),
        Err(TrustedPeerRunError::Detach)
    );
}

#[tokio::test]
async fn ordinary_matching_response_runs_and_detaches() {
    let peer = ScriptedPeer::default();
    assert_eq!(enroll_and_run(&peer, &run(), async |_attachment| Ok(())).await, Ok(()));
    assert_eq!(
        peer.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["enroll", "detach"]
    );
    let request = peer
        .last_enroll
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_default();
    let detached = peer
        .last_detach
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_default();
    assert_eq!(request.native_session_id.as_deref(), Some("session-quinn"));
    assert_eq!(request.installation_id.as_deref(), Some("installation-quinn"));
    assert_eq!(request.collaboration_ref.as_deref(), Some("checkout"));
    assert_eq!(request.display_name.as_deref(), Some("quinn"));
    assert_eq!(detached.connector_id, request.connector_id);
    assert_eq!(detached.peer_id.as_deref(), Some(peer_id().as_str()));
    assert_eq!(detached.generation, Some(1));
}

#[tokio::test]
async fn cancellation_drops_work_without_claiming_detach() {
    let peer = ScriptedPeer::default();
    let run = run();
    let (guard, dropped) = tokio::sync::oneshot::channel::<()>();
    {
        let worker = enroll_and_run(&peer, &run, async move |_| {
            let _guard = guard;
            std::future::pending().await
        });
        tokio::pin!(worker);
        assert!(futures::poll!(&mut worker).is_pending());
    }
    assert!(dropped.await.is_err());
    assert_eq!(
        peer.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["enroll"]
    );
}

#[tokio::test]
async fn ordinary_exit_detaches_after_a_run_failure() {
    let peer = ScriptedPeer::default();
    assert_eq!(
        enroll_and_run(&peer, &run(), async |_attachment| Err(TrustedPeerRunError::Run)).await,
        Err(TrustedPeerRunError::Run)
    );
    assert_eq!(
        peer.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["enroll", "detach"]
    );
}

#[tokio::test]
async fn missing_attachment_never_runs_or_detaches() {
    let peer = ScriptedPeer {
        enroll: Mutex::new(EnrollScript::Response(EnrollResponse::default())),
        ..ScriptedPeer::default()
    };
    let ran = AtomicBool::new(false);
    assert_eq!(
        enroll_and_run(&peer, &run(), async |_attachment| {
            ran.store(true, Ordering::Relaxed);
            Ok(())
        })
        .await,
        Err(TrustedPeerRunError::Attachment)
    );
    assert!(!ran.load(Ordering::Relaxed));
    assert_eq!(
        peer.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["enroll"]
    );
}

#[test]
fn matching_response_ids_for_another_runtime_are_refused() -> Result<(), TrustedPeerRunError> {
    let mut other = mapping();
    other.caller_id = "remy".to_owned();
    let other = TrustedPeerRun::new(other, "checkout_lead", NonZeroU32::MIN)?;
    let request = request_with_connector("connector-1");
    let response = enrolled(attachment("connector-1"));
    assert_eq!(
        require_attachment(other.identity.peer_id(), &request, &response),
        Err(TrustedPeerRunError::Attachment)
    );
    Ok(())
}

#[tokio::test]
async fn mismatched_enrollment_never_runs_or_detaches() {
    let cases = [
        EnrollScript::WrongConnector,
        EnrollScript::MismatchedTopLevelPeerId,
        EnrollScript::ZeroGeneration,
    ];
    for script in cases {
        let peer = ScriptedPeer {
            enroll: Mutex::new(script),
            ..ScriptedPeer::default()
        };
        let ran = AtomicBool::new(false);
        assert_eq!(
            enroll_and_run(&peer, &run(), async |_attachment| {
                ran.store(true, Ordering::Relaxed);
                Ok(())
            })
            .await,
            Err(TrustedPeerRunError::Attachment)
        );
        assert!(!ran.load(Ordering::Relaxed));
        assert_eq!(
            peer.recorded
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_slice(),
            ["enroll"]
        );
    }
}

#[tokio::test]
async fn enrollment_denial_stops_before_work() {
    let peer = ScriptedPeer {
        enroll: Mutex::new(EnrollScript::Deny(TrustedPeerRunError::Enrollment)),
        ..ScriptedPeer::default()
    };
    let ran = AtomicBool::new(false);
    assert_eq!(
        enroll_and_run(&peer, &run(), async |_attachment| {
            ran.store(true, Ordering::Relaxed);
            Ok(())
        })
        .await,
        Err(TrustedPeerRunError::Enrollment)
    );
    assert!(!ran.load(Ordering::Relaxed));
    assert_eq!(
        peer.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["enroll"]
    );
}

#[tokio::test]
async fn detach_error_is_not_reported_as_success() {
    let peer = ScriptedPeer {
        detach: Mutex::new(Err(TrustedPeerRunError::Detach)),
        ..ScriptedPeer::default()
    };
    assert_eq!(
        enroll_and_run(&peer, &run(), async |_attachment| Ok(())).await,
        Err(TrustedPeerRunError::Detach)
    );
    assert_eq!(
        peer.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["enroll", "detach"]
    );
}

#[test]
fn review_uses_enrolled_team_and_requires_a_valid_project() -> Result<(), TrustedPeerRunError> {
    let mut runtime = mapping();
    runtime.team_id = "payments".into();
    let run = TrustedPeerRun::new(runtime, "checkout_lead", NonZeroU32::MIN)?;
    assert!(run.review.is_none());
    let project = |value: &str| trogonai_proto::teams::ProjectId { value: value.into() };
    for invalid in ["", " shop", "shop ", "sh\nop", &"x".repeat(129)] {
        assert_eq!(
            run.review_scope(project(invalid)).err(),
            Some(TrustedPeerRunError::Assignment)
        );
    }
    let scope = run.review_scope(project("shop"))?;
    assert_eq!(scope.team.value.as_deref(), Some("payments"));
    assert_eq!(scope.project.value, "shop");
    Ok(())
}

#[test]
fn expected_reply_is_one_shot_only_and_rejects_self() -> Result<(), TrustedPeerRunError> {
    let original = MessageId::new("mmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmmm")
        .map_err(|_| TrustedPeerRunError::Assignment)?;
    let reviewer = PeerId::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        .map_err(|_| TrustedPeerRunError::Assignment)?;
    let pinned = run().with_expected_reply(original.clone(), reviewer.clone())?;
    assert!(pinned.expected_reply.is_some());
    assert!(pinned.review.is_none());
    assert_eq!(pinned.check_one_shot(), Ok(()));

    assert_eq!(
        run()
            .with_expected_reply(original.clone(), run().identity.peer_id().clone())
            .err(),
        Some(TrustedPeerRunError::Assignment)
    );

    let multi = TrustedPeerRun::new(
        mapping(),
        "checkout_lead",
        NonZeroU32::new(2).ok_or(TrustedPeerRunError::Assignment)?,
    )?;
    assert!(matches!(
        multi.with_expected_reply(original.clone(), reviewer.clone()),
        Err(TrustedPeerRunError::Assignment)
    ));
    assert!(matches!(
        pinned.with_expected_reply(original, reviewer),
        Err(TrustedPeerRunError::Assignment)
    ));
    Ok(())
}
