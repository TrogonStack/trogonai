#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::issue_catalog::{CatalogEntry, CatalogKind, Definition, FieldRule};
#[path = "issues/status_changes.rs"]
mod status_changes_tests;

use board_domain::{
    board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal},
    issue::{FieldValue, IssueChange, IssueError, IssueStatus, NewIssue},
    thread::{Content, ThreadAction},
};
use board_runtime::{
    Store,
    access::Caller,
    feed::{EventFilter, Feed, FeedPayload},
};
use std::collections::BTreeSet;

const BOARD: &str = "brd_01jd0000000000000000000000";

fn caller(id: &str) -> Caller {
    Caller {
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
        access: AccessContext {
            github: None,
            principal: Principal::Person(id.to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [
                Permission::Read,
                Permission::Post,
                Permission::Label,
                Permission::Manage,
            ]
            .into(),
            delegated_cap: None,
        },
    }
}
fn new(channel: &str, title: &str) -> NewIssue {
    NewIssue {
        tenant: Default::default(),
        channel: channel.parse().unwrap(),
        title: title.into(),
        body: "initial".into(),
        status: IssueStatus::Backlog,
        assignees: Default::default(),
        labels: Default::default(),
        issue_type: None,
        milestone: None,
        fields: Default::default(),
    }
}
#[tokio::test]
async fn issue_lifecycle_is_guarded_replayable_and_shares_a_conversation() {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let who = caller("alice");
    store
        .mutate_board(
            BOARD,
            &who,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await
        .unwrap();
    let draft = new("eng", "Bug");
    let (a, b) = tokio::join!(
        store.create_issue(BOARD, &who, draft.clone(), Some("submit")),
        store.create_issue(BOARD, &who, draft.clone(), Some("submit"))
    );
    let issue = a.unwrap();
    assert!(issue.id.starts_with("iss_"));
    assert!(issue.thread_id.starts_with("thr_"));
    assert!(store.get_issue(BOARD, &who, &issue.thread_id).await.is_err());
    assert!(store.read_thread(BOARD, &who, &issue.id).await.is_err());
    assert_eq!(issue.id.get(14..17), Some("brd"));
    assert_eq!(issue, b.unwrap());
    assert_eq!((issue.number, issue.revision), (1, 1));
    assert_eq!(store.get_issue(BOARD, &who, "1").await.unwrap(), issue);
    let conversation = store.read_thread(BOARD, &who, &issue.thread_id).await.unwrap();
    assert_eq!(conversation.channel.as_deref(), Some("eng"));
    store
        .write_message(
            BOARD,
            &who,
            &issue.thread_id,
            None,
            ThreadAction::Reply {
                no_sync: None,
                reply_to: None,
                id: String::new(),
                after: None,
                content: Content {
                    markdown: "I can reproduce it".into(),
                    ..Default::default()
                },
                labels: Default::default(),
            },
        )
        .await
        .unwrap();
    let changes = vec![
        IssueChange::Title("Fix".into()),
        IssueChange::Body("Investigate @ada".into()),
        IssueChange::Assignees(["alice".into(), "ada".into()].into()),
        IssueChange::Labels(["bug".into()].into()),
        IssueChange::IssueType(Some("Bug".into())),
        IssueChange::Milestone(Some("v2".into())),
        IssueChange::Field {
            name: "effort".into(),
            value: Some(FieldValue::Number(2.5)),
        },
        IssueChange::Field {
            name: "release".into(),
            value: Some(FieldValue::Date("2028-02-29".into())),
        },
        IssueChange::Field {
            name: "risk".into(),
            value: Some(FieldValue::SingleSelect("high".into())),
        },
        IssueChange::Field {
            name: "context".into(),
            value: Some(FieldValue::Text("Needs review".into())),
        },
    ];
    let edited = store
        .update_issue(BOARD, &who, &issue.id, Some(1), changes.clone(), Some("edit"))
        .await
        .unwrap();
    assert_eq!(edited.data.status, IssueStatus::Todo);
    assert_eq!(edited.data.assignees.len(), 2);
    let review = store
        .update_issue(
            BOARD,
            &who,
            &issue.id,
            Some(2),
            vec![IssueChange::Status(IssueStatus::InReview)],
            None,
        )
        .await
        .unwrap();
    assert!(review.is_open());
    assert_eq!(review.data.status.category(), "started");
    let (closed, stale) = tokio::join!(
        store.update_issue(
            BOARD,
            &who,
            &issue.id,
            Some(3),
            vec![IssueChange::Status(IssueStatus::Done)],
            None
        ),
        store.update_issue(
            BOARD,
            &who,
            &issue.id,
            Some(3),
            vec![IssueChange::Status(IssueStatus::NotPlanned)],
            None
        ),
    );
    let (closed, err) = match (closed, stale) {
        (Ok(c), Err(e)) | (Err(e), Ok(c)) => (c, e),
        _ => panic!("one guarded update must win"),
    };
    assert!(!closed.is_open());
    assert!(matches!(
        err.chain().find_map(|e| e.downcast_ref::<IssueError>()),
        Some(IssueError::RevisionConflict)
    ));
    let reopened = store
        .update_issue(
            BOARD,
            &who,
            &issue.id,
            Some(4),
            vec![
                IssueChange::Status(IssueStatus::Backlog),
                IssueChange::Field {
                    name: "effort".into(),
                    value: None,
                },
            ],
            None,
        )
        .await
        .unwrap();
    assert!(reopened.is_open());
    assert_eq!(reopened.state_reason(), Some("reopened"));
    assert!(!reopened.data.fields.contains_key("effort"));
    let invalid = store
        .update_issue(
            BOARD,
            &who,
            &issue.id,
            Some(5),
            vec![
                IssueChange::Title("changed".into()),
                IssueChange::Field {
                    name: "date".into(),
                    value: Some(FieldValue::Date("2027-02-29".into())),
                },
            ],
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        invalid.chain().find_map(|e| e.downcast_ref::<IssueError>()),
        Some(IssueError::Invalid(_))
    ));
    drop(store);
    let store = Store::open(js).await.unwrap();
    assert_eq!(store.get_issue(BOARD, &who, "#1").await.unwrap(), reopened);
    assert_eq!(
        store
            .update_issue(BOARD, &who, "1", Some(1), changes, Some("edit"))
            .await
            .unwrap(),
        edited
    );
    assert_eq!(
        store.create_issue(BOARD, &who, draft, Some("submit")).await.unwrap(),
        issue
    );
    let conflict = store
        .create_issue(BOARD, &who, new("eng", "other"), Some("submit"))
        .await
        .unwrap_err();
    assert!(matches!(
        conflict.chain().find_map(|e| e.downcast_ref::<IssueError>()),
        Some(IssueError::KeyConflict)
    ));
    let events = Feed::new(&store)
        .read(
            BOARD,
            &who.access,
            None,
            &EventFilter {
                thread: Some(issue.thread_id.clone()),
                kinds: [
                    "issue.created",
                    "issue.updated",
                    "issue.status_changed",
                    "issue.closed",
                    "issue.reopened",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect(),
                ..Default::default()
            },
            32,
        )
        .await
        .unwrap();
    let revisions = events
        .into_iter()
        .map(|event| match event.event {
            FeedPayload::Issue { revision, .. } => revision,
            _ => panic!("issue event expected"),
        })
        .collect::<Vec<_>>();
    assert_eq!(revisions, [1, 2, 3, 4, 5]);
}

#[tokio::test]
async fn duplicate_cycles_and_hidden_channels_are_enforced_on_reads_writes_and_feed() {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await.unwrap();
    let owner = caller("alice");
    let guest = caller("guest");
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await
        .unwrap();
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Grant(Grant {
                id: "guest-eng".into(),
                grantee: Grantee::Individual(guest.access.principal.clone()),
                pattern: "eng".to_owned().try_into().unwrap(),
                permissions: BTreeSet::from([Permission::Read, Permission::Post]),
            }),
        )
        .await
        .unwrap();
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Grant(Grant {
                id: "owner-eng".into(),
                grantee: Grantee::Individual(owner.access.principal.clone()),
                pattern: "eng".to_owned().try_into().unwrap(),
                permissions: owner.access.role_cap.clone(),
            }),
        )
        .await
        .unwrap();
    let (one, two) = tokio::join!(
        store.create_issue(BOARD, &guest, new("eng", "one"), None),
        store.create_issue(BOARD, &owner, new("secret", "two"), None)
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_ne!(one.number, two.number);
    let duplicate = |id: &str| vec![IssueChange::Status(IssueStatus::Duplicate { canonical: id.into() })];
    assert!(
        store
            .update_issue(BOARD, &guest, &one.id, None, duplicate(&two.id), None)
            .await
            .is_err()
    );
    assert!(
        store
            .create_issue(BOARD, &guest, new("secret", "hidden"), None)
            .await
            .is_err()
    );
    let (a, b) = tokio::join!(
        store.update_issue(BOARD, &owner, &one.id, None, duplicate(&two.id), None),
        store.update_issue(BOARD, &owner, &two.id, None, duplicate(&one.id), None)
    );
    assert_ne!(a.is_ok(), b.is_ok(), "race results: {a:?} {b:?}");
    if b.is_ok() {
        store
            .update_issue(
                BOARD,
                &owner,
                &two.id,
                None,
                vec![IssueChange::Status(IssueStatus::Backlog)],
                None,
            )
            .await
            .unwrap();
        store
            .update_issue(BOARD, &owner, &one.id, None, duplicate(&two.id), None)
            .await
            .unwrap();
    }
    let visible = store.list_issues(BOARD, &guest).await.unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(
        visible[0].data.status,
        IssueStatus::Duplicate {
            canonical: String::new()
        }
    );
    assert!(store.get_issue(BOARD, &guest, &two.id).await.is_err());
    let feed = Feed::new(&store)
        .read(
            BOARD,
            &guest.access,
            None,
            &EventFilter {
                kinds: ["issue.created".into()].into(),
                ..Default::default()
            },
            32,
        )
        .await
        .unwrap();
    assert_eq!(feed.len(), 1);
    assert!(matches!(&feed[0].event,FeedPayload::Issue{id,..} if id==&one.id));
}

#[tokio::test]
async fn metadata_catalog_migrates_existing_issues_and_validates_managed_values() {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let owner = caller("owner");
    let visitor = caller("visitor");
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Create {
                name: "Metadata".into(),
            },
        )
        .await
        .unwrap();
    let mut prior = new("team", "Prior issue");
    prior.labels = ["defect".into(), "unmanaged".into()].into();
    prior.fields.insert("effort".into(), FieldValue::Number(4.5));
    prior.issue_type = Some("Bug".into());
    prior.milestone = Some("Release".into());
    let t = store.create_issue(BOARD, &owner, prior, Some("old")).await.unwrap();
    let entry = |id: &str, name: &str, definition: Definition| CatalogEntry {
        id: id.into(),
        name: name.into(),
        description: "metadata".into(),
        definition,
        revision: 0,
    };
    let effort = entry(
        "points",
        "effort",
        Definition::Field(FieldRule::Number {
            minimum: Some(0.),
            maximum: Some(5.),
        }),
    );
    let label = entry("defect", "defect", Definition::Label { color: "ffcc00".into() });
    let issue_type = entry("bug", "Bug", Definition::IssueType { color: "ffdd00".into() });
    let milestone = entry(
        "v1",
        "Release",
        Definition::Milestone {
            closed: false,
            due_on: Some("2028-02-29".into()),
        },
    );
    let risk = entry(
        "risk",
        "risk",
        Definition::Field(FieldRule::SingleSelect {
            options: vec!["high".into(), "low".into()],
        }),
    );
    for e in [&effort, &label, &issue_type, &milestone, &risk] {
        let saved = store
            .change_issue_metadata(BOARD, &owner, &e.id, 0, Some(e.clone()))
            .await
            .unwrap();
        assert_eq!(saved.revision, 1);
    }
    assert_eq!(
        store
            .list_issue_metadata(BOARD, &owner, Some(CatalogKind::Field))
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(store.get_issue_metadata(BOARD, &visitor, "points").await.is_err());
    assert!(
        store
            .change_issue_metadata(BOARD, &visitor, "defect", 1, None)
            .await
            .is_err()
    );
    let mut too_narrow = effort.clone();
    too_narrow.definition = Definition::Field(FieldRule::Number {
        minimum: Some(5.),
        maximum: None,
    });
    assert!(
        store
            .change_issue_metadata(BOARD, &owner, "points", 1, Some(too_narrow))
            .await
            .is_err()
    );
    for change in [
        IssueChange::Field {
            name: "effort".into(),
            value: Some(FieldValue::Number(-1.)),
        },
        IssueChange::Field {
            name: "effort".into(),
            value: Some(FieldValue::Text("4".into())),
        },
        IssueChange::Field {
            name: "risk".into(),
            value: Some(FieldValue::SingleSelect("medium".into())),
        },
        IssueChange::Labels(["unknown".into()].into()),
        IssueChange::Milestone(Some("not-cataloged".into())),
        IssueChange::IssueType(Some("not-cataloged".into())),
    ] {
        assert!(
            store
                .update_issue(BOARD, &owner, &t.id, None, vec![change], None)
                .await
                .is_err()
        );
    }
    let mut renamed = label.clone();
    renamed.name = "bug".into();
    store
        .change_issue_metadata(BOARD, &owner, "defect", 1, Some(renamed))
        .await
        .unwrap();
    let changed = store.get_issue(BOARD, &owner, &t.id).await.unwrap();
    assert_eq!(changed.data.labels, ["bug".into(), "unmanaged".into()].into());
    assert_eq!(changed.revision, 2);
    let mut renamed = effort;
    renamed.name = "points".into();
    store
        .change_issue_metadata(BOARD, &owner, "points", 1, Some(renamed))
        .await
        .unwrap();
    assert!(
        store
            .change_issue_metadata(BOARD, &owner, "points", 1, None)
            .await
            .is_err()
    );
    store
        .change_issue_metadata(BOARD, &owner, "bug", 1, None)
        .await
        .unwrap();
    store.change_issue_metadata(BOARD, &owner, "v1", 1, None).await.unwrap();
    let restarted = Store::open(js).await.unwrap();
    let migrated = restarted.get_issue(BOARD, &owner, &t.id).await.unwrap();
    assert!(migrated.data.issue_type.is_none() && migrated.data.milestone.is_none());
    assert_eq!(migrated.data.fields["points"], FieldValue::Number(4.5));
    assert!(!migrated.data.fields.contains_key("effort"));
    assert_eq!(migrated.revision, 5);
    restarted
        .change_issue_metadata(BOARD, &owner, "points", 2, None)
        .await
        .unwrap();
    assert!(
        restarted
            .get_issue(BOARD, &owner, &t.id)
            .await
            .unwrap()
            .data
            .fields
            .is_empty()
    );
    assert!(
        restarted
            .change_issue_metadata(BOARD, &owner, "points", 0, Some(risk))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn pins_compete_for_three_board_wide_slots_and_require_board_manage() {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await.unwrap();
    let who = caller("owner");
    store
        .mutate_board(BOARD, &who, BoardAction::Create { name: "pinning".into() })
        .await
        .unwrap();
    let mut ids = Vec::new();
    for i in 0..4 {
        ids.push(
            store
                .create_issue(BOARD, &who, new("eng", &format!("issue {i}")), None)
                .await
                .unwrap()
                .id,
        );
    }
    let mut scoped = who.clone();
    scoped.access.delegated_cap = Some([Permission::Post, Permission::Read].into());
    assert!(
        store
            .update_issue(BOARD, &scoped, &ids[0], None, vec![IssueChange::Pinned(true)], None)
            .await
            .is_err()
    );
    for id in &ids[..2] {
        store
            .update_issue(BOARD, &who, id, None, vec![IssueChange::Pinned(true)], None)
            .await
            .unwrap();
    }
    let (a, b) = tokio::join!(
        store.update_issue(BOARD, &who, &ids[2], None, vec![IssueChange::Pinned(true)], None),
        store.update_issue(BOARD, &who, &ids[3], None, vec![IssueChange::Pinned(true)], None)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(
        store
            .list_issues(BOARD, &who)
            .await
            .unwrap()
            .iter()
            .filter(|i| i.pinned)
            .count(),
        3
    );
    store
        .update_issue(BOARD, &who, &ids[0], None, vec![IssueChange::Pinned(false)], None)
        .await
        .unwrap();
    let free = if a.is_ok() { &ids[3] } else { &ids[2] };
    assert!(
        store
            .update_issue(BOARD, &who, free, None, vec![IssueChange::Pinned(true)], None)
            .await
            .unwrap()
            .pinned
    );
}
