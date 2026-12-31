use trogon_decider::testing::{TestCase, evaluate_decision};
use trogon_decider_runtime::{
    EventDecode, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode,
    SnapshotType,
};

use super::*;

fn content(kind: ArtifactKind, name: &str, body: &str) -> NewArtifact {
    NewArtifact {
        kind,
        name: name.to_owned(),
        body: body.to_owned(),
    }
}

fn command(request: ArtifactRequest) -> ArtifactCommand {
    ArtifactCommand {
        stream_id: "artifacts-iss_00000000000000000000000001".to_owned(),
        issue_id: "iss_00000000000000000000000001".to_owned(),
        new_id: "art_00000000000000000000000001".to_owned(),
        request,
        actor: "actor".to_owned(),
        now_ms: 100,
        receipt: None,
    }
}

fn create(name: &str) -> ArtifactRequest {
    ArtifactRequest::Create(content(ArtifactKind::Generic, name, "Body"))
}

fn apply(state: Artifacts, command: &ArtifactCommand) -> (Artifacts, ArtifactEvent) {
    let (state, events) = evaluate_decision(state, command).unwrap();
    (state, events.into_vec().remove(0))
}

fn saved(event: &ArtifactEvent) -> &Artifact {
    let outcome = event.outcome.as_option().unwrap();
    match outcome.outcome.as_ref().unwrap() {
        ArtifactOutcomeCase::Saved(artifact) => artifact,
        _ => panic!("expected saved artifact"),
    }
}

#[test]
fn artifact_ids_require_a_canonical_prefixed_ulid() {
    for id in [
        "art_",
        "art_1",
        "art_80000000000000000000000000",
        "art_0000000000000000000000000i",
        "iss_00000000000000000000000001",
    ] {
        let mut request = command(create("Plan"));
        request.new_id = id.into();
        TestCase::<ArtifactCommand>::new()
            .given_no_history()
            .when(request)
            .then_error(ArtifactError::Invalid("artifact id"));
    }
}

#[test]
fn artifact_ids_are_checked_on_replay_and_snapshot_reads() {
    let (state, mut event) = apply(Artifacts::default(), &command(create("Plan")));
    let Some(ArtifactOutcomeCase::Saved(artifact)) = event.outcome.get_or_insert_default().outcome.as_mut() else {
        panic!("expected saved artifact");
    };
    artifact.id = "art_".into();
    assert_eq!(
        Artifacts::default().evolve(&event),
        Err(ArtifactError::Invalid("artifact id"))
    );
    let mut snapshot = state_v1::ArtifactsStateSnapshot::from(state);
    snapshot.active[0].id = "art_".into();
    assert!(serde_json::from_value::<Artifacts>(serde_json::to_value(&snapshot).unwrap()).is_err());
    assert_eq!(
        Artifacts::try_from(snapshot),
        Err(ArtifactError::Invalid("artifact id"))
    );
}

#[test]
fn create_assigns_issue_numbers_and_preserves_content() {
    let (state, event) = apply(Artifacts::default(), &command(create("Plan")));
    let artifact = saved(&event);

    assert_eq!(event.kind().unwrap(), "issue.artifact_created");
    assert_eq!(artifact.number, 1);
    assert_eq!(artifact.revision, 1);
    assert_eq!(artifact.content.name, "Plan");
    assert_eq!(artifact.content.body, "Body");
    assert_eq!(state.order(), vec![1]);
    assert_eq!(state.get(1).unwrap().id, "art_00000000000000000000000001");
}

#[test]
fn create_keeps_implicit_order_until_an_artifact_is_moved() {
    let (state, _) = apply(Artifacts::default(), &command(create("One")));
    let mut second = command(create("Two"));
    second.new_id = "art_00000000000000000000000002".to_owned();
    let (state, _) = apply(state, &second);

    assert!(state.order.is_unset());
    assert_eq!(state.order(), vec![1, 2]);
}

#[test]
fn update_checks_the_expected_revision_and_preserves_creation_fields() {
    let (state, _) = apply(Artifacts::default(), &command(create("Plan")));
    let mut update = command(ArtifactRequest::Update {
        number: 1,
        expected: Some(1),
        patch: ArtifactPatch {
            name: Some("Renamed".to_owned()),
            body: None,
        },
    });
    update.now_ms = 200;

    let (state, event) = apply(state, &update);
    let artifact = saved(&event);

    assert_eq!(event.kind().unwrap(), "issue.artifact_updated");
    assert_eq!(artifact.revision, 2);
    assert_eq!(artifact.content.name, "Renamed");
    assert_eq!(artifact.content.body, "Body");
    assert_eq!(artifact.created_at_ms, 100);
    assert_eq!(artifact.updated_at_ms, 200);
    assert_eq!(state.get(1).unwrap().revision, 2);
}

#[test]
fn update_rejects_stale_revisions_and_empty_patches() {
    let (_, created) = apply(Artifacts::default(), &command(create("Plan")));

    TestCase::<ArtifactCommand>::new()
        .given([created.clone()])
        .when(command(ArtifactRequest::Update {
            number: 1,
            expected: Some(2),
            patch: ArtifactPatch {
                name: Some("Renamed".to_owned()),
                body: None,
            },
        }))
        .then_error(ArtifactError::RevisionConflict);

    TestCase::<ArtifactCommand>::new()
        .given([created])
        .when(command(ArtifactRequest::Update {
            number: 1,
            expected: Some(1),
            patch: ArtifactPatch::default(),
        }))
        .then_error(ArtifactError::Invalid("empty patch"));
}

#[test]
fn delete_removes_the_artifact_and_its_order_entry() {
    let (state, _) = apply(Artifacts::default(), &command(create("One")));
    let mut second = command(create("Two"));
    second.new_id = "art_00000000000000000000000002".to_owned();
    let (state, _) = apply(state, &second);
    let token = Artifacts::order_token("iss_00000000000000000000000001", &state.order());
    let (state, _) = apply(
        state,
        &command(ArtifactRequest::Move {
            number: 2,
            before: Some(1),
            expected_order: token,
        }),
    );

    let (state, event) = apply(
        state,
        &command(ArtifactRequest::Delete {
            number: 1,
            expected: Some(1),
        }),
    );

    assert_eq!(event.kind().unwrap(), "issue.artifact_deleted");
    assert_eq!(state.order(), vec![2]);
    assert_eq!(state.get(2).unwrap().number, 2);
    assert_eq!(state.get(1), Err(ArtifactError::Missing));
}

#[test]
fn move_requires_the_current_order_token() {
    let (state, one) = apply(Artifacts::default(), &command(create("One")));
    let mut second = command(create("Two"));
    second.new_id = "art_00000000000000000000000002".to_owned();
    let (state, two) = apply(state, &second);
    let token = Artifacts::order_token("iss_00000000000000000000000001", &state.order());

    let (state, moved) = apply(
        state,
        &command(ArtifactRequest::Move {
            number: 2,
            before: Some(1),
            expected_order: token.clone(),
        }),
    );

    assert_eq!(moved.kind().unwrap(), "issue.artifact_moved");
    assert_eq!(state.order(), vec![2, 1]);
    TestCase::<ArtifactCommand>::new()
        .given([one, two, moved])
        .when(command(ArtifactRequest::Move {
            number: 1,
            before: None,
            expected_order: token,
        }))
        .then_error(ArtifactError::RevisionConflict);
}

#[test]
fn idempotency_receipts_replay_and_reject_key_reuse() {
    let mut create = command(create("Plan"));
    create.receipt = Some(ArtifactReceipt {
        key: "create-key".to_owned(),
        fingerprint: [1; 32],
    });
    let (_, created) = apply(Artifacts::default(), &create);

    TestCase::<ArtifactCommand>::new()
        .given([created.clone()])
        .when(create.clone())
        .then_error(ArtifactError::Applied { number: 1, revision: 1 });

    let mut conflicting = create.clone();
    conflicting.receipt = Some(ArtifactReceipt {
        key: "create-key".to_owned(),
        fingerprint: [2; 32],
    });
    TestCase::<ArtifactCommand>::new()
        .given([created])
        .when(conflicting)
        .then_error(ArtifactError::KeyConflict);
}

#[test]
fn media_attaches_to_the_saved_artifact_and_event() {
    let request = ArtifactRequest::WithMedia {
        request: Box::new(ArtifactRequest::Create(content(ArtifactKind::Generic, "Plan", ""))),
        change: MediaChange::Attach(vec![Upload {
            name: "diagram.png".to_owned(),
            content: vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3],
        }]),
    };
    let mut command = command(request);

    let (state, event) = apply(Artifacts::default(), &command);
    let artifact = saved(&event);

    assert_eq!(event.uploads.len(), 1);
    assert_eq!(event.uploads[0].name, "diagram.png");
    assert_eq!(artifact.media.len(), 1);
    assert_eq!(artifact.media[0].content_type, "image/png");
    assert_eq!(
        artifact.content.body,
        format!("![diagram.png](board-media:{})", artifact.media[0].id)
    );

    command.request = ArtifactRequest::Update {
        number: 1,
        expected: Some(1),
        patch: ArtifactPatch {
            name: None,
            body: Some("Body".to_owned()),
        },
    };
    let (_, event) = apply(state, &command);
    assert_eq!(saved(&event).media.len(), 1);
}

#[test]
fn event_codec_uses_the_generated_type_and_public_kind() {
    let (_, event) = apply(Artifacts::default(), &command(create("Plan")));

    assert_eq!(event.event_type().unwrap(), "trogonai.board.artifacts.v1.ArtifactEvent");
    let encoded = EventEncode::encode(&event).unwrap();
    let decoded = ArtifactEvent::decode(trogon_decider::EventData::new(event.event_type().unwrap(), &encoded))
        .unwrap()
        .unwrap();

    assert_eq!(decoded, event);
    assert_eq!(decoded.kind().unwrap(), "issue.artifact_created");
}

#[test]
fn state_snapshot_payload_round_trips_the_decider_state() {
    let (state, _) = apply(Artifacts::default(), &command(create("Plan")));

    assert_eq!(
        <Artifacts as SnapshotType>::snapshot_type().unwrap().as_str(),
        "trogonai.board.artifacts.state.v1.ArtifactsStateSnapshot"
    );
    let payload: &state_v1::ArtifactsStateSnapshot = state.as_ref();
    let encoded = SnapshotPayloadEncode::encode(payload).unwrap();
    let decoded =
        <state_v1::ArtifactsStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded))
            .unwrap();

    assert_eq!(Artifacts::try_from(decoded).unwrap(), state);
}
