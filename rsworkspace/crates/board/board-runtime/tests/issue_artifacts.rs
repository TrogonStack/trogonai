#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;
use board_domain::{
    artifact::{ArtifactKind, ArtifactPatch, ArtifactRequest, NewArtifact},
    board::{AccessContext, BoardAction, ChannelPattern, Grant, Grantee, Permission, Principal},
    issue::{IssueStatus, NewIssue},
};
use board_runtime::{Store, access::Caller};
const BOARD: &str = "brd_01jd0000000000000000000012";

fn caller(name: &str) -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person(name.to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
        can_create_board: true,
        profile_details: None,
        credential_until: None,
        profile: None,
    }
}
fn create(kind: ArtifactKind, name: &str) -> ArtifactRequest {
    ArtifactRequest::Create(NewArtifact {
        name: name.into(),
        kind,
        body: format!("content {name}"),
    })
}
#[tokio::test]
async fn artifacts_have_monotonic_issue_numbers_and_revision_guarded_replayable_writes() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let owner = caller("owner");
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Create {
                name: "Artifacts".into(),
            },
        )
        .await
        .unwrap();
    let issue = store
        .create_issue(
            BOARD,
            &owner,
            NewIssue {
                tenant: Default::default(),
                title: "Release".into(),
                body: String::new(),
                channel: "dev".parse().unwrap(),
                status: IssueStatus::Todo,
                fields: Default::default(),
                labels: Default::default(),
                assignees: Default::default(),
                milestone: None,
                issue_type: None,
            },
            None,
        )
        .await
        .unwrap();
    let id = &issue.id;
    let cmd = create(ArtifactKind::EmbeddedHtml, "Report");
    let (left, right) = tokio::join!(
        store.mutate_issue_artifact(BOARD, &owner, id, cmd.clone(), Some("create")),
        store.mutate_issue_artifact(BOARD, &owner, id, cmd.clone(), Some("create"))
    );
    let first = left.unwrap();
    assert_eq!(first, right.unwrap());
    assert_eq!(first.version().unwrap(), (1, 1));
    assert!(
        store
            .mutate_issue_artifact(
                BOARD,
                &owner,
                id,
                create(ArtifactKind::Plan, "Conflicting input"),
                Some("create")
            )
            .await
            .is_err()
    );
    for (kind, name) in [
        (ArtifactKind::Link, "Link"),
        (ArtifactKind::Plan, "Plan"),
        (ArtifactKind::Generic, "Note"),
    ] {
        store
            .mutate_issue_artifact(BOARD, &owner, id, create(kind, name), None)
            .await
            .unwrap();
    }
    let (page, next) = store.list_issue_artifacts(BOARD, &owner, id, 0, 2).await.unwrap();
    assert_eq!(page.iter().map(|a| a.number).collect::<Vec<_>>(), [1, 2]);
    assert!(page.iter().all(|artifact| artifact.id.starts_with("art_")));
    let (page, next) = store
        .list_issue_artifacts(BOARD, &owner, id, next.unwrap(), 2)
        .await
        .unwrap();
    assert_eq!(page.iter().map(|a| a.number).collect::<Vec<_>>(), [3, 4]);
    assert!(next.is_none());
    let edit = |name: &str| ArtifactRequest::Update {
        number: 1,
        expected: Some(1),
        patch: ArtifactPatch {
            name: Some(name.into()),
            body: None,
        },
    };
    let other = Store::open(js.clone()).await.unwrap();
    let (a, b) = tokio::join!(
        store.mutate_issue_artifact(BOARD, &owner, id, edit("First"), Some("one")),
        other.mutate_issue_artifact(BOARD, &owner, id, edit("Second"), Some("two"))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let (name, key, result) = if let Ok(v) = a {
        ("First", "one", v)
    } else {
        ("Second", "two", b.unwrap())
    };
    assert_eq!(result.version().unwrap(), (1, 2));
    let (versions, cursor) = other.artifact_versions(BOARD, &owner, id, 1, 0, 1).await.unwrap();
    assert_eq!(versions[0].content.name, "Report");
    assert_eq!(cursor, Some(1));
    let (versions, cursor) = other.artifact_versions(BOARD, &owner, id, 1, 1, 1).await.unwrap();
    assert_eq!(versions[0].content.name, name);
    assert_eq!(cursor, None);
    let history_reader = caller("no-grants");
    assert!(other.artifact_version(BOARD, &history_reader, id, 1, 1).await.is_err());
    let (_, _, order) = store
        .ordered_issue_artifacts(BOARD, &owner, id, 0, 1, None)
        .await
        .unwrap();
    let movement = ArtifactRequest::Move {
        number: 4,
        before: Some(2),
        expected_order: order.clone(),
    };
    let moved = store
        .mutate_issue_artifact(BOARD, &owner, id, movement.clone(), Some("reorder"))
        .await
        .unwrap();
    assert_eq!(moved.version().unwrap(), (4, 1));
    assert!(
        other
            .ordered_issue_artifacts(BOARD, &owner, id, 1, 3, Some(&order))
            .await
            .is_err()
    );
    assert!(
        other
            .mutate_issue_artifact(BOARD, &owner, id, movement.clone(), Some("stale"))
            .await
            .is_err()
    );
    assert_eq!(
        other
            .mutate_issue_artifact(BOARD, &owner, id, movement, Some("reorder"))
            .await
            .unwrap(),
        moved
    );
    let (ordered, _, _) = other
        .ordered_issue_artifacts(BOARD, &owner, id, 0, 10, None)
        .await
        .unwrap();
    assert_eq!(ordered.iter().map(|a| a.number).collect::<Vec<_>>(), [1, 4, 2, 3]);
    let (versions, _) = other.artifact_versions(BOARD, &owner, id, 4, 0, 10).await.unwrap();
    assert_eq!(versions.len(), 1);
    let filter = board_domain::filter::EventFilter {
        thread: Some(issue.thread_id.clone()),
        kinds: ["issue.artifact_moved".to_owned()].into(),
        ..Default::default()
    };
    let feed = board_runtime::feed::Feed::new(&store);
    let events = feed.read(BOARD, &owner.access, None, &filter, 10).await.unwrap();
    assert_eq!(events.len(), 1);
    assert!(
        matches!(&events[0].event, board_runtime::feed::FeedPayload::Artifact { issue_id, number: 4, revision: 1, .. } if issue_id == id)
    );
    let remove = ArtifactRequest::Delete {
        number: 1,
        expected: Some(2),
    };
    let deleted = store
        .mutate_issue_artifact(BOARD, &owner, id, remove.clone(), Some("del"))
        .await
        .unwrap();
    assert_eq!(deleted.version().unwrap(), (1, 3));
    let store = Store::open(js).await.unwrap();
    assert!(store.artifact_version(BOARD, &owner, id, 1, 1).await.is_err());
    let (ordered, _, _) = store
        .ordered_issue_artifacts(BOARD, &owner, id, 0, 10, None)
        .await
        .unwrap();
    assert_eq!(ordered.iter().map(|a| a.number).collect::<Vec<_>>(), [4, 2, 3]);
    assert!(store.get_issue_artifact(BOARD, &owner, id, 1).await.is_err());
    assert_eq!(
        store
            .mutate_issue_artifact(BOARD, &owner, id, cmd, Some("create"))
            .await
            .unwrap(),
        first
    );
    assert_eq!(
        store
            .mutate_issue_artifact(BOARD, &owner, id, edit(name), Some(key))
            .await
            .unwrap(),
        result
    );
    assert_eq!(
        store
            .mutate_issue_artifact(BOARD, &owner, id, remove, Some("del"))
            .await
            .unwrap(),
        deleted
    );
    assert_eq!(
        store
            .mutate_issue_artifact(BOARD, &owner, id, create(ArtifactKind::Generic, "Next"), None)
            .await
            .unwrap()
            .version()
            .unwrap(),
        (5, 1)
    );
    let reader = caller("reader");
    assert!(store.list_issue_artifacts(BOARD, &reader, id, 0, 10).await.is_err());
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Grant(Grant {
                id: "reader".into(),
                grantee: Grantee::Individual(reader.access.principal.clone()),
                pattern: ChannelPattern::Everywhere,
                permissions: [Permission::Read].into(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .get_issue_artifact(BOARD, &reader, id, 2)
            .await
            .unwrap()
            .content
            .kind,
        ArtifactKind::Link
    );
    assert!(
        store
            .mutate_issue_artifact(BOARD, &reader, id, create(ArtifactKind::Link, "denied"), None)
            .await
            .is_err()
    );
    for bad in [
        ArtifactRequest::Create(NewArtifact {
            kind: ArtifactKind::Plan,
            name: " ".into(),
            body: "content".into(),
        }),
        ArtifactRequest::Update {
            number: 2,
            expected: None,
            patch: ArtifactPatch::default(),
        },
        ArtifactRequest::Update {
            number: 2,
            expected: None,
            patch: ArtifactPatch {
                name: None,
                body: Some(String::new()),
            },
        },
    ] {
        assert!(store.mutate_issue_artifact(BOARD, &owner, id, bad, None).await.is_err());
    }
}
