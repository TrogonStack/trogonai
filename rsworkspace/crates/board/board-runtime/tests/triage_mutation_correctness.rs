#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use board_domain::{
    board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal},
    issue::{IssueError, IssueStatus, NewIssue},
    issue_form::{IssueForm, Submission, TriageRoutingRule, TriageSettings},
    thread::{ConversationAction, ConversationActionCase, ThreadAction},
    triage::TriageState,
};
use board_runtime::{
    Store,
    access::Caller,
    issue_relationships::BoardCallers,
    issues::{
        transfers::test_hook::{CrashAfter, INTERRUPT},
        triage::{
            AcceptTriage, DuplicateTriage, FormSubmission, TriageView,
            test_hook::{BEFORE_TRIAGE_COMMIT, CommitGate},
        },
    },
};

const BOARD: &str = "brd_01jd0000000000000000000100";
const OTHER: &str = "brd_01jd0000000000000000000101";

#[derive(Clone)]
struct Scope(Caller);

impl BoardCallers for Scope {
    async fn caller(&self, _board: &str) -> Result<Option<Caller>> {
        Ok(Some(self.0.clone()))
    }
}

fn caller(id: &str, permissions: &[Permission]) -> Caller {
    Caller {
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
        access: AccessContext {
            github: None,
            principal: Principal::Person(id.to_owned().try_into().unwrap()),
            groups: BTreeSet::new(),
            role_cap: permissions.iter().copied().collect(),
            delegated_cap: None,
        },
    }
}

fn owner() -> Caller {
    caller(
        "owner",
        &[
            Permission::Read,
            Permission::Post,
            Permission::Label,
            Permission::Manage,
        ],
    )
}

fn billing() -> Caller {
    caller("billing", &[Permission::Read, Permission::Post, Permission::Label])
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

fn form() -> IssueForm {
    IssueForm {
        id: "intake".into(),
        revision: 0,
        name: "Intake".into(),
        description: String::new(),
        channel: "eng".parse().unwrap(),
        default_title: "Incoming report".into(),
        body: String::new(),
        labels: ["Billing".to_owned()].into(),
        assignees: BTreeSet::new(),
        issue_type: None,
        milestone: None,
        elements: Vec::new(),
        triage: TriageSettings {
            enabled: true,
            rules: vec![TriageRoutingRule {
                id: "billing".into(),
                label: "Billing".into(),
                reviewer: "billing".into(),
            }],
        },
    }
}

fn submission(title: &str) -> Submission {
    Submission {
        form_id: "intake".into(),
        revision: 1,
        title: Some(title.into()),
        answers: BTreeMap::new(),
    }
}

async fn create_board(store: &Store, board: &str) -> Result<()> {
    store
        .mutate_board(
            board,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    Ok(())
}

async fn grant(
    store: &Store,
    board: &str,
    grantee: &Caller,
    id: &str,
    pattern: &str,
    permissions: &[Permission],
) -> Result<()> {
    store
        .mutate_board(
            board,
            &owner(),
            BoardAction::Grant(Grant {
                id: id.into(),
                pattern: pattern.to_owned().try_into()?,
                grantee: Grantee::Individual(grantee.access.principal.clone()),
                permissions: permissions.iter().copied().collect(),
            }),
        )
        .await?;
    Ok(())
}

async fn intake(
    store: &Store,
    board: &str,
    reviewers: &BTreeMap<String, Caller>,
    title: &str,
    key: &str,
) -> Result<FormSubmission> {
    let reviewers = reviewers.clone();
    store
        .submit_issue_form_with_triage(
            board,
            &owner(),
            submission(title),
            Some(key),
            |_, _| async { Ok(BTreeSet::new()) },
            move |_, reviewer| {
                let reviewers = reviewers.clone();
                async move { Ok(reviewers.get(&reviewer).cloned()) }
            },
        )
        .await
}

async fn lock_issue(store: &Store, board: &str, thread_id: &str, key: &str) -> Result<()> {
    store
        .write_message(
            board,
            &owner(),
            thread_id,
            Some(key.into()),
            ThreadAction::Collaborate(ConversationAction {
                action: Some(ConversationActionCase::Lock(Box::default())),
            }),
        )
        .await?;
    Ok(())
}

fn verify_owner() -> impl Fn(board_domain::board::ChannelPath, String) -> std::future::Ready<Result<Option<Principal>>>
{
    |_, id: String| {
        std::future::ready(Ok(
            (id == "owner").then(|| Principal::Person("owner".to_owned().try_into().unwrap()))
        ))
    }
}

#[tokio::test]
async fn accept_and_duplicate_are_guarded_by_a_locked_thread() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    create_board(&store, BOARD).await?;
    let billing = billing();
    grant(
        &store,
        BOARD,
        &billing,
        "billing",
        "*",
        &[Permission::Read, Permission::Label],
    )
    .await?;
    store.save_issue_form(BOARD, &owner(), 0, form()).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);

    let accepted = intake(&store, BOARD, &reviewers, "Locked accept", "locked-accept").await?;
    let accepted_entry = accepted.triage_entry.clone().unwrap();
    lock_issue(&store, BOARD, &accepted.issue.thread_id, "lock-accept").await?;
    assert!(
        store
            .accept_triage_entry(
                BOARD,
                &billing,
                AcceptTriage {
                    entry_id: accepted_entry.id.clone(),
                    expected: accepted_entry.revision,
                    classification: "Bug".into(),
                    assignee: "owner".into(),
                    key: Some("locked-accept-key".into()),
                },
                verify_owner(),
            )
            .await
            .is_err()
    );
    let pending = store
        .triage_for_issue(BOARD, &billing, &accepted.issue.id)
        .await?
        .unwrap();
    assert_eq!(pending.state, TriageState::Pending);
    assert!(pending.decision.is_none());

    let manager = store
        .accept_triage_entry(
            BOARD,
            &owner(),
            AcceptTriage {
                entry_id: accepted_entry.id.clone(),
                expected: accepted_entry.revision,
                classification: "Bug".into(),
                assignee: "owner".into(),
                key: Some("locked-accept-key".into()),
            },
            verify_owner(),
        )
        .await?;
    assert!(manager.applied);
    assert_eq!(manager.decision.outcome, TriageState::Accepted);

    let duplicated = intake(&store, BOARD, &reviewers, "Locked duplicate", "locked-duplicate").await?;
    let duplicate_entry = duplicated.triage_entry.clone().unwrap();
    let target = store
        .create_issue(
            BOARD,
            &owner(),
            NewIssue {
                tenant: Default::default(),
                channel: "eng".parse().unwrap(),
                title: "Canonical".into(),
                body: String::new(),
                status: IssueStatus::Todo,
                assignees: BTreeSet::new(),
                labels: BTreeSet::new(),
                issue_type: None,
                milestone: None,
                fields: Default::default(),
            },
            None,
        )
        .await?;
    lock_issue(&store, BOARD, &duplicated.issue.thread_id, "lock-duplicate").await?;
    let billing_scope = Scope(billing.clone());
    let owner_scope = Scope(owner());
    assert!(
        store
            .duplicate_triage_entry(
                BOARD,
                &billing_scope,
                &billing,
                DuplicateTriage {
                    entry_id: duplicate_entry.id.clone(),
                    expected: duplicate_entry.revision,
                    target: target.id.clone(),
                    key: Some("locked-duplicate-key".into()),
                },
            )
            .await
            .is_err()
    );
    let pending = store
        .triage_for_issue(BOARD, &billing, &duplicated.issue.id)
        .await?
        .unwrap();
    assert_eq!(pending.state, TriageState::Pending);
    assert!(pending.decision.is_none());

    let manager = store
        .duplicate_triage_entry(
            BOARD,
            &owner_scope,
            &owner(),
            DuplicateTriage {
                entry_id: duplicate_entry.id.clone(),
                expected: duplicate_entry.revision,
                target: target.id.clone(),
                key: Some("locked-duplicate-key".into()),
            },
        )
        .await?;
    assert!(manager.applied);
    assert_eq!(manager.decision.outcome, TriageState::Duplicate);
    Ok(())
}

#[tokio::test]
async fn a_decided_entry_replays_after_its_issue_is_deleted() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    create_board(&store, BOARD).await?;
    let billing = billing();
    grant(
        &store,
        BOARD,
        &billing,
        "billing",
        "*",
        &[Permission::Read, Permission::Label],
    )
    .await?;
    store.save_issue_form(BOARD, &owner(), 0, form()).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    let submitted = intake(&store, BOARD, &reviewers, "Replay delete", "replay-delete").await?;
    let entry = submitted.triage_entry.clone().unwrap();
    let accepted = store
        .accept_triage_entry(
            BOARD,
            &billing,
            AcceptTriage {
                entry_id: entry.id.clone(),
                expected: entry.revision,
                classification: "Bug".into(),
                assignee: "owner".into(),
                key: Some("replay-delete-key".into()),
            },
            verify_owner(),
        )
        .await?;
    assert!(accepted.applied);
    let issue = store.get_issue(BOARD, &owner(), &submitted.issue.id).await?;
    store
        .delete_issue(BOARD, &owner(), &submitted.issue.id, issue.revision)
        .await?;

    let replay = store
        .accept_triage_entry(
            BOARD,
            &billing,
            AcceptTriage {
                entry_id: entry.id.clone(),
                expected: entry.revision,
                classification: "Bug".into(),
                assignee: "owner".into(),
                key: Some("replay-delete-key".into()),
            },
            |_, _| async { panic!("a decided replay must not resolve the assignee again") },
        )
        .await?;
    assert!(!replay.applied);
    assert_eq!(replay.decision, accepted.decision);
    assert_eq!(replay.entry.revision, accepted.entry.revision);
    Ok(())
}

#[tokio::test]
async fn a_deleted_issue_cannot_leave_a_due_snooze_that_breaks_queue_reads() -> Result<()> {
    let broker = common::Server::start_restartable().await;
    let store = Store::open(broker.jetstream().await).await?;
    create_board(&store, BOARD).await?;
    let billing = billing();
    grant(
        &store,
        BOARD,
        &billing,
        "billing",
        "*",
        &[Permission::Read, Permission::Label],
    )
    .await?;
    store.save_issue_form(BOARD, &owner(), 0, form()).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    let submitted = intake(&store, BOARD, &reviewers, "Orphan snooze", "orphan-snooze").await?;
    let entry = submitted.triage_entry.clone().unwrap();
    let until = now_ms() + 2_000;
    let snoozed = store
        .snooze_triage_entry(BOARD, &billing, &entry.id, entry.revision, until)
        .await?;
    let issue = store.get_issue(BOARD, &owner(), &submitted.issue.id).await?;
    store
        .delete_issue(BOARD, &owner(), &submitted.issue.id, issue.revision)
        .await?;
    tokio::time::sleep(Duration::from_millis((until + 1).saturating_sub(now_ms()))).await;

    assert!(
        store
            .list_triage_entries(BOARD, &owner(), TriageView::All)
            .await?
            .is_empty()
    );
    assert!(
        store
            .triage_for_issue(BOARD, &billing, &submitted.issue.id)
            .await?
            .is_none()
    );
    let error = store
        .accept_triage_entry(
            BOARD,
            &billing,
            AcceptTriage {
                entry_id: entry.id.clone(),
                expected: snoozed.revision,
                classification: "Bug".into(),
                assignee: "owner".into(),
                key: Some("orphan-accept".into()),
            },
            |_, _| async { panic!("a deleted issue must not resolve an assignee") },
        )
        .await
        .unwrap_err();
    assert!(
        error
            .chain()
            .any(|cause| matches!(cause.downcast_ref::<IssueError>(), Some(IssueError::Missing))),
        "{error:?}"
    );

    drop(store);
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    assert!(
        store
            .list_triage_entries(BOARD, &owner(), TriageView::All)
            .await?
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn triage_mutations_refuse_an_issue_locked_for_transfer() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    for board in [BOARD, OTHER] {
        create_board(&store, board).await?;
    }
    let billing = billing();
    grant(
        &store,
        BOARD,
        &billing,
        "billing",
        "*",
        &[Permission::Read, Permission::Label],
    )
    .await?;
    store.save_issue_form(BOARD, &owner(), 0, form()).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    let submitted = intake(&store, BOARD, &reviewers, "Transfer lock", "transfer-lock").await?;
    let entry = submitted.triage_entry.clone().unwrap();
    let owner_scope = Scope(owner());
    let interrupted = INTERRUPT
        .scope(
            CrashAfter::SourceLock,
            store.transfer_issue(BOARD, &owner_scope, &submitted.issue.id, OTHER, None, "transfer-lock"),
        )
        .await
        .unwrap_err();
    assert!(interrupted.to_string().contains("SourceLock"));

    let error = store
        .accept_triage_entry(
            BOARD,
            &billing,
            AcceptTriage {
                entry_id: entry.id.clone(),
                expected: entry.revision,
                classification: "Bug".into(),
                assignee: "owner".into(),
                key: Some("transfer-accept".into()),
            },
            |_, _| async { panic!("a transfer-locked issue must not resolve an assignee") },
        )
        .await
        .unwrap_err();
    assert!(
        error.chain().any(|cause| matches!(
            cause.downcast_ref::<IssueError>(),
            Some(IssueError::TransferLocked { .. })
        )),
        "{error:?}"
    );

    let billing_scope = Scope(billing.clone());
    let error = store
        .duplicate_triage_entry(
            BOARD,
            &billing_scope,
            &billing,
            DuplicateTriage {
                entry_id: entry.id.clone(),
                expected: entry.revision,
                target: "unused".into(),
                key: Some("transfer-duplicate".into()),
            },
        )
        .await
        .unwrap_err();
    assert!(
        error.chain().any(|cause| matches!(
            cause.downcast_ref::<IssueError>(),
            Some(IssueError::TransferLocked { .. })
        )),
        "{error:?}"
    );

    let pending = store
        .triage_for_issue(BOARD, &billing, &submitted.issue.id)
        .await?
        .unwrap();
    assert_eq!(pending.state, TriageState::Pending);
    assert!(pending.decision.is_none());
    Ok(())
}

#[tokio::test]
async fn duplicate_decisions_hide_a_target_the_reviewer_cannot_currently_read() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    create_board(&store, BOARD).await?;
    let billing = billing();
    grant(
        &store,
        BOARD,
        &billing,
        "billing",
        "eng",
        &[Permission::Read, Permission::Label],
    )
    .await?;
    for (id, pattern) in [("owner-eng", "eng"), ("owner-secret", "secret")] {
        grant(
            &store,
            BOARD,
            &owner(),
            id,
            pattern,
            &[
                Permission::Read,
                Permission::Post,
                Permission::Label,
                Permission::Manage,
            ],
        )
        .await?;
    }
    store.save_issue_form(BOARD, &owner(), 0, form()).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    let submitted = intake(&store, BOARD, &reviewers, "Hidden target", "hidden-target").await?;
    let entry = submitted.triage_entry.clone().unwrap();
    let target = store
        .create_issue(
            BOARD,
            &owner(),
            NewIssue {
                tenant: Default::default(),
                channel: "secret".parse().unwrap(),
                title: "Private canonical".into(),
                body: String::new(),
                status: IssueStatus::Todo,
                assignees: BTreeSet::new(),
                labels: BTreeSet::new(),
                issue_type: None,
                milestone: None,
                fields: Default::default(),
            },
            None,
        )
        .await?;
    let scope = Scope(owner());
    let decided = store
        .duplicate_triage_entry(
            BOARD,
            &scope,
            &owner(),
            DuplicateTriage {
                entry_id: entry.id.clone(),
                expected: entry.revision,
                target: target.id.clone(),
                key: Some("hidden-target-key".into()),
            },
        )
        .await?;
    assert_eq!(decided.decision.duplicate_of.as_deref(), Some(target.id.as_str()));

    let visible_to_reviewer = store
        .triage_for_issue(BOARD, &billing, &submitted.issue.id)
        .await?
        .unwrap();
    assert_eq!(visible_to_reviewer.decision.unwrap().duplicate_of, None);
    let listed = store.list_triage_entries(BOARD, &billing, TriageView::All).await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].decision.as_ref().unwrap().duplicate_of, None);

    let visible_to_owner = store
        .triage_for_issue(BOARD, &owner(), &submitted.issue.id)
        .await?
        .unwrap();
    assert_eq!(
        visible_to_owner.decision.unwrap().duplicate_of.as_deref(),
        Some(target.id.as_str())
    );
    Ok(())
}

#[tokio::test]
async fn cross_board_duplicate_decisions_follow_the_callers_current_target_visibility() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    for board in [BOARD, OTHER] {
        create_board(&store, board).await?;
    }
    let billing = billing();
    grant(
        &store,
        BOARD,
        &billing,
        "billing",
        "*",
        &[Permission::Read, Permission::Label],
    )
    .await?;
    store.save_issue_form(BOARD, &owner(), 0, form()).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    let submitted = intake(&store, BOARD, &reviewers, "Cross-board target", "cross-board-target").await?;
    let entry = submitted.triage_entry.clone().unwrap();
    let target = store
        .create_issue(
            OTHER,
            &owner(),
            NewIssue {
                tenant: Default::default(),
                channel: "eng".parse().unwrap(),
                title: "Other board canonical".into(),
                body: String::new(),
                status: IssueStatus::Todo,
                assignees: BTreeSet::new(),
                labels: BTreeSet::new(),
                issue_type: None,
                milestone: None,
                fields: Default::default(),
            },
            None,
        )
        .await?;
    let owner_scope = Scope(owner());
    let decided = store
        .duplicate_triage_entry(
            BOARD,
            &owner_scope,
            &owner(),
            DuplicateTriage {
                entry_id: entry.id.clone(),
                expected: entry.revision,
                target: format!("{OTHER}/{}", target.id),
                key: Some("cross-board-target-key".into()),
            },
        )
        .await?;
    assert!(decided.applied);

    let billing_scope = Scope(billing.clone());
    let hidden = store
        .triage_for_issue_scoped(BOARD, &billing_scope, &submitted.issue.id)
        .await?
        .unwrap();
    assert_eq!(hidden.decision.unwrap().duplicate_of, None);

    let visible = store
        .triage_for_issue_scoped(BOARD, &owner_scope, &submitted.issue.id)
        .await?
        .unwrap();
    assert_eq!(
        visible.decision.unwrap().duplicate_of.as_deref(),
        Some(format!("{OTHER}/{}", target.id).as_str())
    );
    Ok(())
}

#[tokio::test]
async fn opposing_duplicate_decisions_cannot_commit_a_cycle() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    for board in [BOARD, OTHER] {
        create_board(&store, board).await?;
        store.save_issue_form(board, &owner(), 0, form()).await?;
    }
    let reviewers = BTreeMap::from([("billing".to_owned(), billing())]);
    let left = intake(&store, BOARD, &reviewers, "Left", "cycle-left").await?;
    let right = intake(&store, OTHER, &reviewers, "Right", "cycle-right").await?;
    let left_entry = left.triage_entry.clone().unwrap();
    let right_entry = right.triage_entry.clone().unwrap();
    let scope = Scope(owner());
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let left_owner = owner();
    let right_owner = owner();

    let left_decision = BEFORE_TRIAGE_COMMIT.scope(
        CommitGate::new(gate.clone()),
        store.duplicate_triage_entry(
            BOARD,
            &scope,
            &left_owner,
            DuplicateTriage {
                entry_id: left_entry.id.clone(),
                expected: left_entry.revision,
                target: format!("{OTHER}/{}", right.issue.id),
                key: Some("cycle-left-key".into()),
            },
        ),
    );
    let right_decision = BEFORE_TRIAGE_COMMIT.scope(
        CommitGate::new(gate),
        store.duplicate_triage_entry(
            OTHER,
            &scope,
            &right_owner,
            DuplicateTriage {
                entry_id: right_entry.id.clone(),
                expected: right_entry.revision,
                target: format!("{BOARD}/{}", left.issue.id),
                key: Some("cycle-right-key".into()),
            },
        ),
    );
    let (left_result, right_result) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(left_decision, right_decision)
    })
    .await?;

    let failures = [&left_result, &right_result]
        .into_iter()
        .filter(|result| result.is_err())
        .count();
    assert_eq!(failures, 1, "left={left_result:?}, right={right_result:?}");
    let error = match (&left_result, &right_result) {
        (Err(error), _) | (_, Err(error)) => error,
        _ => unreachable!(),
    };
    assert!(
        error
            .chain()
            .any(|cause| matches!(cause.downcast_ref::<IssueError>(), Some(IssueError::DuplicateCycle))),
        "{error:?}"
    );

    let left_issue = store.get_issue(BOARD, &owner(), &left.issue.id).await?;
    let right_issue = store.get_issue(OTHER, &owner(), &right.issue.id).await?;
    assert_eq!(
        [
            matches!(left_issue.data.status, IssueStatus::Duplicate { .. }),
            matches!(right_issue.data.status, IssueStatus::Duplicate { .. }),
        ]
        .into_iter()
        .filter(|duplicate| *duplicate)
        .count(),
        1
    );
    Ok(())
}
