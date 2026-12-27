#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use anyhow::Result;
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    issue::{Issue, IssueStatus, NewIssue},
    issue_relationships::{RelationshipAction as Action, RelationshipEvent, RelationshipEventCase, v1},
};
use board_runtime::{Store, access::Caller, issue_relationships::BoardCallers};
use trogon_decider::{EventEncode, EventType};

const FIRST: &str = "brd_01jd0000000000000000000030";
const SECOND: &str = "brd_01jd0000000000000000000031";

struct Credentials {
    who: Caller,
    only: Option<&'static str>,
}

impl BoardCallers for Credentials {
    async fn caller(&self, board: &str) -> Result<Option<Caller>> {
        Ok(self.only.is_none_or(|scope| scope == board).then(|| self.who.clone()))
    }
}

struct RacingCaller<'a> {
    credentials: &'a Credentials,
    barrier: &'a tokio::sync::Barrier,
    first: std::sync::atomic::AtomicBool,
}
impl BoardCallers for RacingCaller<'_> {
    async fn caller(&self, board: &str) -> Result<Option<Caller>> {
        if self.first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.barrier.wait().await;
        }
        self.credentials.caller(board).await
    }
}

async fn create(store: &Store, board: &str, caller: &Caller, title: &str) -> Issue {
    store
        .create_issue(
            board,
            caller,
            NewIssue {
                tenant: Default::default(),
                title: title.into(),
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
        .unwrap()
}

#[tokio::test]
async fn tenant_graph_survives_restart_rejects_opposing_edges_and_redacts_remote_children() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let first = Store::open(js.clone()).await.unwrap();
    let second = Store::open(js.clone()).await.unwrap();
    let caller = Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("owner".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
        can_create_board: true,
        profile_details: None,
        credential_until: None,
        profile: None,
    };
    let all = Credentials {
        who: caller.clone(),
        only: None,
    };
    let scoped = Credentials {
        who: caller.clone(),
        only: Some(FIRST),
    };
    for board in [FIRST, SECOND] {
        first
            .mutate_board(board, &caller, BoardAction::Create { name: board.into() })
            .await
            .unwrap();
    }
    let a = create(&first, FIRST, &caller, "First").await;
    let b = create(&first, SECOND, &caller, "Second").await;
    let c = create(&first, FIRST, &caller, "Third").await;
    let barrier = tokio::sync::Barrier::new(2);
    let racer = || RacingCaller {
        credentials: &all,
        barrier: &barrier,
        first: true.into(),
    };
    let (left, right) = (racer(), racer());
    let (first_write, second_write) = tokio::join!(
        first.change_scoped_relationship(
            FIRST,
            &left,
            &a.id,
            Action::AddRelated {
                issue_id: format!("{SECOND}/1")
            }
        ),
        second.change_scoped_relationship(
            SECOND,
            &right,
            &b.id,
            Action::AddRelated {
                issue_id: format!("{FIRST}/2")
            }
        )
    );
    first_write.unwrap();
    second_write.unwrap();
    let remote = format!("{SECOND}/{}", b.id);
    let a_remote = format!("{FIRST}/{}", a.id);
    let local_link = RelationshipEvent {
        event: Some(RelationshipEventCase::RelatedAdded(Box::new(v1::RelatedAdded {
            issue_id: a.id.clone(),
            other_issue_id: c.id.clone(),
        }))),
    };
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Trogon-Event-Type", local_link.event_type().unwrap());
    headers.insert(
        "Nats-Msg-Id",
        trogon_std::NowV7::now_v7(&trogon_std::UuidV7Generator).to_string(),
    );
    js.publish_with_headers(
        format!("trogonai.board.v1.events.{FIRST}.issue_relationships.relationships"),
        headers,
        local_link.encode().unwrap().into(),
    )
    .await
    .unwrap()
    .await
    .unwrap();
    let b_parent = Action::SetParent {
        parent: format!("{FIRST}/1"),
        before: None,
    };
    let a_parent = Action::SetParent {
        parent: format!("{SECOND}/1"),
        before: None,
    };
    assert!(
        first
            .change_scoped_relationship(FIRST, &scoped, &a.id, a_parent.clone())
            .await
            .is_err()
    );
    first
        .change_scoped_relationship(SECOND, &all, &b.id, b_parent)
        .await
        .unwrap();
    let restarted = Store::open(js).await.unwrap();
    let visible = restarted.scoped_relationships(FIRST, &all, &a.id).await.unwrap();
    assert_eq!(visible.children, std::slice::from_ref(&remote));
    assert!(visible.related.contains(&c.id) && visible.related.contains(&remote));
    assert_eq!(visible.hierarchy_issues[&remote].title, b.data.title);
    assert_eq!(visible.progress.total, 1);
    let hidden = restarted.scoped_relationships(FIRST, &scoped, &a.id).await.unwrap();
    assert!(hidden.children.is_empty());
    assert!(!hidden.hierarchy_issues.contains_key(&remote));
    assert_eq!(hidden.progress.total, 0);
    assert!(
        restarted
            .change_scoped_relationship(FIRST, &all, &a.id, a_parent)
            .await
            .is_err()
    );
    first
        .mutate_issue_relationship(
            FIRST,
            &caller,
            &c.id,
            Action::SetParent {
                parent: a.id.clone(),
                before: None,
            },
        )
        .await
        .unwrap();
    first
        .change_scoped_relationship(
            FIRST,
            &all,
            &c.id,
            Action::SetParent {
                parent: remote.clone(),
                before: None,
            },
        )
        .await
        .unwrap();
    let loop_through_partner = first
        .mutate_issue_relationship(
            FIRST,
            &caller,
            &a.id,
            Action::SetParent {
                parent: c.id.clone(),
                before: None,
            },
        )
        .await;
    assert!(loop_through_partner.is_err());
    let move_back = Action::SetParent {
        parent: a.id.clone(),
        before: None,
    };
    assert!(
        first
            .change_scoped_relationship(FIRST, &scoped, &c.id, move_back.clone())
            .await
            .is_err()
    );
    first
        .change_scoped_relationship(FIRST, &all, &c.id, move_back)
        .await
        .unwrap();
    let (l, r) = tokio::join!(
        first.change_scoped_relationship(
            FIRST,
            &all,
            &a.id,
            Action::AddBlocks {
                blocked: remote.clone()
            }
        ),
        second.change_scoped_relationship(SECOND, &all, &b.id, Action::AddBlocks { blocked: a_remote }),
    );
    assert_ne!(l.is_ok(), r.is_ok(), "{l:?}, {r:?}");
    let visible = first.scoped_relationships(FIRST, &all, &a.id).await.unwrap();
    assert_eq!(visible.children, [remote.clone(), c.id.clone()]);
    let filter = board_runtime::feed::EventFilter {
        thread: Some(a.thread_id.clone()),
        kinds: ["issue.child_placed".into()].into(),
        ..Default::default()
    };
    let feed = board_runtime::feed::Feed::new(&restarted);
    let events = feed
        .read_scoped(
            FIRST,
            &caller.access,
            board_runtime::feed::FeedPage { after: None, limit: 50 },
            &filter,
            || async { Ok(caller.access.clone()) },
            Some(&all),
        )
        .await
        .unwrap();
    assert_eq!(events.len(), 4);
    let hidden = feed
        .read_scoped(
            FIRST,
            &caller.access,
            board_runtime::feed::FeedPage { after: None, limit: 50 },
            &filter,
            || async { Ok(caller.access.clone()) },
            Some(&scoped),
        )
        .await
        .unwrap();
    assert_eq!(hidden.len(), 1);
    assert!(!serde_json::to_string(&hidden).unwrap().contains(SECOND));
    let status = |canonical: String| board_domain::issue::IssueChange::Status(IssueStatus::Duplicate { canonical });
    let (l, r) = tokio::join!(
        first.update_scoped_issue(FIRST, &all, &a.id, None, vec![status(remote.clone())], None),
        second.change_scoped_relationship(
            SECOND,
            &all,
            &b.id,
            Action::MarkDuplicate {
                canonical: format!("{FIRST}/1")
            }
        )
    );
    assert_ne!(l.is_ok(), r.is_ok(), "{l:?}, {r:?}");
    let view = first.scoped_relationships(FIRST, &all, &a.id).await.unwrap();
    if l.is_ok() {
        assert_eq!(view.duplicate_of.as_ref(), Some(&remote));
        let hidden = first.get_scoped_issue(FIRST, &scoped, &a.id).await.unwrap();
        assert_eq!(
            hidden.data.status,
            IssueStatus::Duplicate {
                canonical: String::new()
            }
        );
        assert!(
            first
                .change_scoped_relationship(FIRST, &scoped, &a.id, Action::UnmarkDuplicate)
                .await
                .is_err()
        );
    } else {
        assert_eq!(view.duplicates, std::slice::from_ref(&remote));
        assert!(
            first
                .scoped_relationships(FIRST, &scoped, &a.id)
                .await
                .unwrap()
                .duplicates
                .is_empty()
        );
    }
    let (canonical_board, canonical_id) = if l.is_ok() { (SECOND, &b.id) } else { (FIRST, &a.id) };
    let filter = board_runtime::feed::EventFilter {
        thread: board_domain::board::issue_thread_id(canonical_id),
        kinds: ["issue.duplicate_marked".into()].into(),
        ..Default::default()
    };
    let incoming = feed
        .read_scoped(
            canonical_board,
            &caller.access,
            board_runtime::feed::FeedPage { after: None, limit: 10 },
            &filter,
            || async { Ok(caller.access.clone()) },
            Some(&all),
        )
        .await
        .unwrap();
    assert_eq!(incoming.len(), 1);
    assert!(
        matches!(&incoming[0].event, board_runtime::feed::FeedPayload::DuplicateRelationship { canonical_issue_id, .. } if canonical_issue_id == canonical_id)
    );
    let no_partner = Credentials {
        only: Some(canonical_board),
        who: caller.clone(),
    };
    let hidden = feed
        .read_scoped(
            canonical_board,
            &caller.access,
            board_runtime::feed::FeedPage { after: None, limit: 10 },
            &filter,
            || async { Ok(caller.access.clone()) },
            Some(&no_partner),
        )
        .await
        .unwrap();
    assert!(hidden.is_empty());
    first
        .mutate_board(
            SECOND,
            &caller,
            BoardAction::Revoke {
                grant_id: "creator".into(),
            },
        )
        .await
        .unwrap();
    let revoked = first.scoped_relationships(FIRST, &all, &a.id).await.unwrap();
    assert_eq!(revoked.children, std::slice::from_ref(&c.id));
    assert_eq!(revoked.progress.total, 1);
    assert!(revoked.duplicates.is_empty() && revoked.duplicate_of.is_none());
    let removed = first
        .change_scoped_relationship(FIRST, &all, &a.id, Action::AddRelated { issue_id: remote })
        .await;
    assert!(removed.is_err());
}
