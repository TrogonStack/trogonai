#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use anyhow::Result;
use board_domain::{
    board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal},
    issue::{IssueError, IssueStatus},
    issue_form::{IssueForm, Submission, TriageRoutingRule, TriageSettings},
    triage::TriageState,
    workflow::WorkflowIntent,
    workflow_step::{WorkflowBaseStatus, WorkflowStepId},
};
use board_runtime::{
    Store,
    access::Caller,
    feed::{EventFilter, Feed, FeedPayload},
    issue_relationships::BoardCallers,
    issues::triage::{AcceptTriage, DuplicateTriage, TriageView},
};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BOARD: &str = "brd-01jd0000000000000000000000";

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

fn reviewer(id: &str) -> Caller {
    caller(id, &[Permission::Read, Permission::Post, Permission::Label])
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

struct Scope(Caller);

impl BoardCallers for Scope {
    fn caller(&self, board: &str) -> impl Future<Output = Result<Option<Caller>>> + Send {
        let caller = (board == BOARD).then(|| self.0.clone());
        async move { Ok(caller) }
    }
}

fn form(rules: Vec<TriageRoutingRule>) -> IssueForm {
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
        triage: TriageSettings { enabled: true, rules },
    }
}

fn submission() -> Submission {
    Submission {
        form_id: "intake".into(),
        revision: 1,
        title: Some("Duplicate invoice".into()),
        answers: BTreeMap::new(),
    }
}

async fn grant(store: &Store, grantee: &Caller, id: &str, permissions: &[Permission]) -> Result<()> {
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Grant(Grant {
                id: id.into(),
                pattern: "*".to_owned().try_into()?,
                grantee: Grantee::Individual(grantee.access.principal.clone()),
                permissions: permissions.iter().copied().collect(),
            }),
        )
        .await?;
    Ok(())
}

async fn intake(
    store: &Store,
    reviewers: &BTreeMap<String, Caller>,
    key: &str,
) -> Result<board_runtime::issues::triage::FormSubmission> {
    let reviewers = reviewers.clone();
    store
        .submit_issue_form_with_triage(
            BOARD,
            &owner(),
            submission(),
            Some(key),
            |_, _| async { Ok(BTreeSet::new()) },
            move |_, reviewer| {
                let reviewers = reviewers.clone();
                async move { Ok(reviewers.get(&reviewer).cloned()) }
            },
        )
        .await
}

#[tokio::test]
async fn intake_dedupes_submission_identity_routes_and_never_enqueues_a_worker() -> Result<()> {
    let broker = common::Server::start_restartable().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let billing = reviewer("billing");
    grant(&store, &billing, "billing", &[Permission::Read, Permission::Label]).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    store
        .save_issue_form(
            BOARD,
            &owner(),
            0,
            form(vec![
                TriageRoutingRule {
                    id: "billing".into(),
                    label: "Billing".into(),
                    reviewer: "billing".into(),
                },
                TriageRoutingRule {
                    id: "never".into(),
                    label: "Billing".into(),
                    reviewer: "owner".into(),
                },
            ]),
        )
        .await?;

    let first = intake(&store, &reviewers, "submission").await?;
    let replay = intake(&store, &reviewers, "submission").await?;
    assert_eq!(first.issue, replay.issue);
    assert_eq!(first.triage_entry, replay.triage_entry);
    let entry = first.triage_entry.unwrap();
    assert_eq!(entry.rule_id.as_deref(), Some("billing"));
    assert_eq!(entry.requested_reviewer.as_deref(), Some("billing"));
    assert_eq!(entry.reviewer.as_deref(), Some("billing"));
    assert_eq!(entry.state, TriageState::Pending);
    assert_eq!(entry.revision, 1);
    assert_eq!(store.list_issues(BOARD, &owner()).await?.len(), 1);
    assert_eq!(
        store.list_triage_entries(BOARD, &owner(), TriageView::All).await?.len(),
        1
    );
    assert!(
        store
            .read_thread(BOARD, &owner(), &first.issue.id)
            .await?
            .task()
            .is_none()
    );

    let requests = store.pending_review_requests(BOARD, &billing).await?;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].board, BOARD);
    assert_eq!(requests[0].issue_id, first.issue.id);
    assert_eq!(requests[0].recipient, "billing");
    assert_eq!(requests[0].triage_entry_id, entry.id);
    assert_eq!(requests[0].revision, 1);
    assert!(store.pending_review_requests(BOARD, &owner()).await?.is_empty());

    drop(store);
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    let recovered = intake(&store, &reviewers, "submission").await?;
    assert_eq!(recovered.issue, first.issue);
    assert_eq!(recovered.triage_entry.unwrap(), entry);
    Ok(())
}

#[tokio::test]
async fn unmatched_or_inaccessible_reviewers_fall_back_to_unassigned() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let reviewers = BTreeMap::new();
    store
        .save_issue_form(
            BOARD,
            &owner(),
            0,
            form(vec![TriageRoutingRule {
                id: "billing".into(),
                label: "Billing".into(),
                reviewer: "ghost".into(),
            }]),
        )
        .await?;
    let submitted = intake(&store, &reviewers, "unassigned").await?;
    let entry = submitted.triage_entry.unwrap();
    assert_eq!(entry.rule_id.as_deref(), Some("billing"));
    assert_eq!(entry.requested_reviewer.as_deref(), Some("ghost"));
    assert_eq!(entry.reviewer, None);
    assert_eq!(
        store
            .list_triage_entries(BOARD, &owner(), TriageView::Unassigned)
            .await?
            .len(),
        1
    );
    assert_eq!(
        store
            .list_triage_entries(BOARD, &owner(), TriageView::Active)
            .await?
            .len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn accept_applies_classification_and_assignment_and_resolves_the_request() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let billing = reviewer("billing");
    grant(&store, &billing, "billing", &[Permission::Read, Permission::Label]).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    store
        .save_issue_form(
            BOARD,
            &owner(),
            0,
            form(vec![TriageRoutingRule {
                id: "billing".into(),
                label: "Billing".into(),
                reviewer: "billing".into(),
            }]),
        )
        .await?;
    let submitted = intake(&store, &reviewers, "accept").await?;
    let entry = submitted.triage_entry.unwrap();
    let result =
        store
            .accept_triage_entry(
                BOARD,
                &billing,
                AcceptTriage {
                    entry_id: entry.id.clone(),
                    expected: entry.revision,
                    classification: "Bug".into(),
                    assignee: "owner".into(),
                    key: Some("accept-key".into()),
                },
                |_, id| async move {
                    Ok((id == "owner").then(|| Principal::Person("owner".to_owned().try_into().unwrap())))
                },
            )
            .await?;
    assert!(result.applied);
    assert_eq!(result.decision.outcome, TriageState::Accepted);
    assert_eq!(result.decision.classification.as_deref(), Some("Bug"));
    assert_eq!(result.decision.assignee.as_deref(), Some("owner"));
    let issue = store.get_issue(BOARD, &owner(), &submitted.issue.id).await?;
    assert_eq!(issue.data.issue_type.as_deref(), Some("Bug"));
    assert_eq!(issue.data.assignees, ["owner".to_owned()].into());
    assert_eq!(issue.data.status, IssueStatus::Todo);
    assert_eq!(result.entry.state, TriageState::Accepted);
    assert!(
        store
            .list_triage_entries(BOARD, &owner(), TriageView::Active)
            .await?
            .is_empty()
    );
    assert!(store.pending_review_requests(BOARD, &billing).await?.is_empty());
    let replayed = store
        .accept_triage_entry(
            BOARD,
            &billing,
            AcceptTriage {
                entry_id: entry.id.clone(),
                expected: entry.revision,
                classification: "Bug".into(),
                assignee: "owner".into(),
                key: Some("accept-key".into()),
            },
            |_, _| async { anyhow::bail!("assignee must not be resolved again") },
        )
        .await?;
    assert!(!replayed.applied);
    assert_eq!(replayed.decision, result.decision);
    assert_eq!(store.get_issue(BOARD, &owner(), &submitted.issue.id).await?, issue);
    Ok(())
}

#[tokio::test]
async fn decline_requires_a_reason_and_leaves_the_issue_untouched() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let billing = reviewer("billing");
    grant(&store, &billing, "billing", &[Permission::Read, Permission::Label]).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    store
        .save_issue_form(
            BOARD,
            &owner(),
            0,
            form(vec![TriageRoutingRule {
                id: "billing".into(),
                label: "Billing".into(),
                reviewer: "billing".into(),
            }]),
        )
        .await?;
    let submitted = intake(&store, &reviewers, "decline").await?;
    let entry = submitted.triage_entry.unwrap();
    assert!(
        store
            .decline_triage_entry(BOARD, &billing, &entry.id, entry.revision, " ", None)
            .await
            .is_err()
    );
    assert_eq!(
        store
            .triage_for_issue(BOARD, &billing, &submitted.issue.id)
            .await?
            .unwrap()
            .state,
        TriageState::Pending
    );
    let before = store.get_issue(BOARD, &owner(), &submitted.issue.id).await?;
    let declined = store
        .decline_triage_entry(
            BOARD,
            &billing,
            &entry.id,
            entry.revision,
            "Not actionable",
            Some("decline-key"),
        )
        .await?;
    assert!(declined.applied);
    assert_eq!(declined.decision.reason.as_deref(), Some("Not actionable"));
    assert_eq!(declined.entry.state, TriageState::Declined);
    assert_eq!(store.get_issue(BOARD, &owner(), &submitted.issue.id).await?, before);
    Ok(())
}

#[tokio::test]
async fn duplicate_requires_a_distinct_visible_target_and_uses_duplicate_rules() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let billing = reviewer("billing");
    grant(&store, &billing, "billing", &[Permission::Read, Permission::Label]).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    store
        .save_issue_form(
            BOARD,
            &owner(),
            0,
            form(vec![TriageRoutingRule {
                id: "billing".into(),
                label: "Billing".into(),
                reviewer: "billing".into(),
            }]),
        )
        .await?;
    let submitted = intake(&store, &reviewers, "duplicate").await?;
    let entry = submitted.triage_entry.unwrap();
    let target = store
        .create_issue(
            BOARD,
            &owner(),
            board_domain::issue::NewIssue {
                tenant: Default::default(),
                channel: "eng".parse().unwrap(),
                title: "Canonical invoice".into(),
                body: String::new(),
                status: IssueStatus::Backlog,
                assignees: BTreeSet::new(),
                labels: BTreeSet::new(),
                issue_type: None,
                milestone: None,
                fields: Default::default(),
            },
            None,
        )
        .await?;
    assert!(
        store
            .duplicate_triage_entry(
                BOARD,
                &Scope(billing.clone()),
                &billing,
                DuplicateTriage {
                    entry_id: entry.id.clone(),
                    expected: entry.revision,
                    target: submitted.issue.id.clone(),
                    key: None,
                },
            )
            .await
            .is_err()
    );
    assert_eq!(
        store
            .triage_for_issue(BOARD, &billing, &submitted.issue.id)
            .await?
            .unwrap()
            .state,
        TriageState::Pending
    );
    let marked = store
        .duplicate_triage_entry(
            BOARD,
            &Scope(billing.clone()),
            &billing,
            DuplicateTriage {
                entry_id: entry.id.clone(),
                expected: entry.revision,
                target: target.id.clone(),
                key: Some("duplicate-key".into()),
            },
        )
        .await?;
    assert!(marked.applied);
    assert_eq!(marked.decision.duplicate_of.as_deref(), Some(target.id.as_str()));
    let issue = store.get_issue(BOARD, &owner(), &submitted.issue.id).await?;
    assert_eq!(
        issue.data.status,
        IssueStatus::Duplicate {
            canonical: target.id.clone()
        }
    );
    Ok(())
}

#[test]
fn triage_queue_read_stays_below_the_large_future_threshold() {
    // Measure the future type without opening a broker or polling the queue.
    fn future_size<F: Future>(_: impl FnOnce(&'static Store) -> F) -> usize {
        std::mem::size_of::<F>()
    }

    let who = owner();
    let bytes = future_size(|store| store.list_triage_entries(BOARD, &who, TriageView::Active));
    assert!(bytes < 16 * 1024, "triage queue read future is {bytes} bytes");
}

#[tokio::test]
async fn shared_snooze_returns_once_due_and_personal_reads_do_not_change_it() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let billing = reviewer("billing");
    grant(&store, &billing, "billing", &[Permission::Read, Permission::Label]).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    store
        .save_issue_form(
            BOARD,
            &owner(),
            0,
            form(vec![TriageRoutingRule {
                id: "billing".into(),
                label: "Billing".into(),
                reviewer: "billing".into(),
            }]),
        )
        .await?;
    let submitted = intake(&store, &reviewers, "snooze").await?;
    let entry = submitted.triage_entry.unwrap();
    let initial_deadline = now_ms() + 60_000;
    let snoozed = store
        .snooze_triage_entry(BOARD, &billing, &entry.id, entry.revision, initial_deadline)
        .await?;
    assert_eq!(snoozed.state, TriageState::Snoozed);
    assert_eq!(snoozed.snoozed_until_ms, Some(initial_deadline));
    assert!(
        store
            .list_triage_entries(BOARD, &owner(), TriageView::Active)
            .await?
            .is_empty()
    );
    assert_eq!(
        store
            .list_triage_entries(BOARD, &owner(), TriageView::Snoozed)
            .await?
            .len(),
        1
    );
    assert!(store.pending_review_requests(BOARD, &billing).await?.is_empty());
    // Reading the issue is the personal, non-mutating path; it must not move the shared timer.
    let _ = store.get_issue(BOARD, &billing, &submitted.issue.id).await?;
    assert_eq!(
        store
            .triage_for_issue(BOARD, &billing, &submitted.issue.id)
            .await?
            .unwrap()
            .snoozed_until_ms,
        Some(initial_deadline)
    );
    // Admission reads the broker before validating the deadline. Allow for that
    // round trip and wait only for the remaining time after the write.
    let due = now_ms() + 3_000;
    let rescheduled = store
        .snooze_triage_entry(BOARD, &billing, &entry.id, snoozed.revision, due)
        .await?;
    tokio::time::sleep(Duration::from_millis(due.saturating_sub(now_ms()))).await;
    let active = store.list_triage_entries(BOARD, &owner(), TriageView::Active).await?;
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].state, TriageState::Pending);
    assert_eq!(active[0].snoozed_until_ms, None);
    assert!(active[0].is_pending_at(now_ms()));
    assert_eq!(active[0].revision, rescheduled.revision + 1);
    let requests = store.pending_review_requests(BOARD, &billing).await?;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].triage_entry_id, entry.id);
    assert_eq!(requests[0].revision, active[0].revision);
    Ok(())
}

#[tokio::test]
async fn concurrent_dispositions_commit_one_outcome_and_return_it_to_the_loser() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let billing = reviewer("billing");
    grant(&store, &billing, "billing", &[Permission::Read, Permission::Label]).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    store
        .save_issue_form(
            BOARD,
            &owner(),
            0,
            form(vec![TriageRoutingRule {
                id: "billing".into(),
                label: "Billing".into(),
                reviewer: "billing".into(),
            }]),
        )
        .await?;
    let submitted = intake(&store, &reviewers, "race").await?;
    let entry = submitted.triage_entry.unwrap();
    let before = store.get_issue(BOARD, &owner(), &submitted.issue.id).await?;
    let verify = |_, id: String| async move {
        Ok((id == "owner").then(|| Principal::Person("owner".to_owned().try_into().unwrap())))
    };
    let owner_caller = owner();
    let (accepted, declined) = tokio::join!(
        store.accept_triage_entry(
            BOARD,
            &billing,
            AcceptTriage {
                entry_id: entry.id.clone(),
                expected: entry.revision,
                classification: "Bug".into(),
                assignee: "owner".into(),
                key: Some("race-accept".into()),
            },
            verify,
        ),
        store.decline_triage_entry(
            BOARD,
            &owner_caller,
            &entry.id,
            entry.revision,
            "Not planned",
            Some("race-decline"),
        )
    );
    let accepted = accepted?;
    let declined = declined?;
    assert_ne!(accepted.applied, declined.applied);
    let winner = if accepted.applied { &accepted } else { &declined };
    assert_eq!(accepted.decision, declined.decision);
    assert_eq!(accepted.decision, winner.decision);
    assert_eq!(accepted.entry.state, winner.entry.state);
    let after = store.get_issue(BOARD, &owner(), &submitted.issue.id).await?;
    assert_eq!(
        after.revision,
        before.revision + u64::from(accepted.applied && accepted.decision.outcome == TriageState::Accepted)
    );
    Ok(())
}

#[tokio::test]
async fn triage_visibility_is_limited_to_authorized_reviewers() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let billing = reviewer("billing");
    let reader = caller("reader", &[Permission::Read, Permission::Post]);
    grant(&store, &billing, "billing", &[Permission::Read, Permission::Label]).await?;
    grant(&store, &reader, "reader", &[Permission::Read, Permission::Post]).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    store
        .save_issue_form(
            BOARD,
            &owner(),
            0,
            form(vec![TriageRoutingRule {
                id: "billing".into(),
                label: "Billing".into(),
                reviewer: "billing".into(),
            }]),
        )
        .await?;
    let submitted = intake(&store, &reviewers, "private").await?;
    let outsider = caller("outsider", &[Permission::Read, Permission::Post, Permission::Label]);
    assert!(
        store
            .list_triage_entries(BOARD, &outsider, TriageView::All)
            .await?
            .is_empty()
    );
    assert!(
        store
            .list_triage_entries(BOARD, &reader, TriageView::All)
            .await?
            .is_empty()
    );
    assert!(store.pending_review_requests(BOARD, &outsider).await?.is_empty());
    assert!(
        store
            .triage_for_issue(BOARD, &outsider, &submitted.issue.id)
            .await
            .is_err()
    );
    assert_eq!(
        store.list_triage_entries(BOARD, &billing, TriageView::All).await?.len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn invalid_intake_decisions_leave_the_entry_pending() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let billing = reviewer("billing");
    grant(&store, &billing, "billing", &[Permission::Read, Permission::Label]).await?;
    let reviewers = BTreeMap::from([("billing".to_owned(), billing.clone())]);
    store
        .save_issue_form(
            BOARD,
            &owner(),
            0,
            form(vec![TriageRoutingRule {
                id: "billing".into(),
                label: "Billing".into(),
                reviewer: "billing".into(),
            }]),
        )
        .await?;
    let submitted = intake(&store, &reviewers, "invalid").await?;
    let entry = submitted.triage_entry.unwrap();
    let error = store
        .accept_triage_entry(
            BOARD,
            &billing,
            AcceptTriage {
                entry_id: entry.id.clone(),
                expected: entry.revision,
                classification: "Bug".into(),
                assignee: "ghost".into(),
                key: None,
            },
            |_, _| async { Ok(None) },
        )
        .await
        .unwrap_err();
    assert!(error.chain().any(|cause| matches!(
        cause.downcast_ref::<board_domain::triage::TriageError>(),
        Some(board_domain::triage::TriageError::Invalid(_))
    )));
    assert_eq!(
        store
            .triage_for_issue(BOARD, &billing, &submitted.issue.id)
            .await?
            .unwrap()
            .state,
        TriageState::Pending
    );
    let stale = store
        .decline_triage_entry(BOARD, &billing, &entry.id, entry.revision + 1, "late", None)
        .await
        .unwrap_err();
    assert!(stale.chain().any(|cause| matches!(
        cause.downcast_ref::<board_domain::triage::TriageError>(),
        Some(board_domain::triage::TriageError::RevisionConflict)
    )));
    Ok(())
}

#[allow(dead_code)]
fn assert_issue_error(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| matches!(cause.downcast_ref::<IssueError>(), Some(IssueError::RevisionConflict)))
}

#[tokio::test]
async fn triage_submission_retry_survives_reviewer_directory_outage() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    store
        .save_issue_form(
            BOARD,
            &owner(),
            0,
            form(vec![TriageRoutingRule {
                id: "billing".into(),
                label: "Billing".into(),
                reviewer: "owner".into(),
            }]),
        )
        .await?;
    let first = intake(&store, &BTreeMap::from([("owner".into(), owner())]), "retry").await?;
    let retry = store
        .submit_issue_form_with_triage(
            BOARD,
            &owner(),
            submission(),
            Some("retry"),
            |_, _| async { Ok(BTreeSet::new()) },
            |_, _| async { anyhow::bail!("retry consulted the unavailable directory") },
        )
        .await;
    assert!(
        retry.is_ok(),
        "a recorded submission must not resolve the reviewer again"
    );
    let retry = retry?;
    assert_eq!(retry.issue.id, first.issue.id);
    assert_eq!(retry.triage_entry, first.triage_entry);
    Ok(())
}

#[tokio::test]
async fn triage_submission_keeps_the_queue_private_on_creation_and_retry() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .mutate_board(
            BOARD,
            &owner(),
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    store.save_issue_form(BOARD, &owner(), 0, form(Vec::new())).await?;
    let reporter = caller("reporter", &[Permission::Read, Permission::Post]);
    grant(&store, &reporter, "reporter", &[Permission::Read, Permission::Post]).await?;
    let submit = || {
        store.submit_issue_form_with_triage(
            BOARD,
            &reporter,
            submission(),
            Some("private"),
            |_, _| async { Ok(BTreeSet::new()) },
            |_, _| async { Ok(None) },
        )
    };
    let first = submit().await?;
    let entry = store.triage_for_issue(BOARD, &owner(), &first.issue.id).await?.unwrap();
    store
        .decline_triage_entry(BOARD, &owner(), &entry.id, entry.revision, "Internal note", None)
        .await?;
    let retry = submit().await?;
    assert_eq!(first.issue.id, retry.issue.id);
    assert!(
        retry.triage_entry.is_none(),
        "private decision returned to the reporter"
    );
    assert!(first.triage_entry.is_none(), "queue entry returned to the reporter");
    assert_eq!(
        store.list_triage_entries(BOARD, &owner(), TriageView::All).await?.len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn triage_workflow_records_the_step_on_assignment_and_duplicate() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    store
        .mutate_board(
            BOARD,
            &who,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    store.save_issue_form(BOARD, &who, 0, form(vec![])).await?;
    let canonical = intake(&store, &BTreeMap::new(), "canonical").await?;
    let copy = intake(&store, &BTreeMap::new(), "copy").await?;
    for (revision, base_status, id, name) in [
        (0, WorkflowBaseStatus::InProgress, "wfs-investigating", "Investigating"),
        (1, WorkflowBaseStatus::Duplicate, "wfs-reported", "Already reported"),
    ] {
        store
            .change_workflow(
                BOARD,
                &who,
                revision,
                WorkflowIntent::CreateStep {
                    step_id: WorkflowStepId::parse(id)?,
                    name: name.into(),
                    base_status,
                    position: Some(7),
                    make_default: true,
                },
            )
            .await?;
    }
    let entry = canonical.triage_entry.unwrap();
    store
        .accept_triage_entry(
            BOARD,
            &who,
            AcceptTriage {
                entry_id: entry.id,
                expected: entry.revision,
                classification: "Bug".into(),
                assignee: "worker".into(),
                key: None,
            },
            |_, id| async move { Ok(Some(Principal::Workload(id.try_into()?))) },
        )
        .await?;
    let entry = copy.triage_entry.unwrap();
    store
        .duplicate_triage_entry(
            BOARD,
            &Scope(who.clone()),
            &who,
            DuplicateTriage {
                entry_id: entry.id,
                expected: entry.revision,
                target: canonical.issue.id.clone(),
                key: None,
            },
        )
        .await?;
    let events = Feed::new(&store)
        .read(BOARD, &who.access, None, &EventFilter::default(), 64)
        .await?;
    for (source, expected_step, name) in [
        (canonical.issue, "wfs-investigating", "Investigating"),
        (copy.issue, "wfs-reported", "Already reported"),
    ] {
        let issue = store.get_issue(BOARD, &who, &source.id).await?;
        assert_eq!(issue.workflow_step_id, Some(WorkflowStepId::parse(expected_step)?));
        if issue.data.status == IssueStatus::InProgress {
            assert_eq!(issue.started_at_ms, Some(issue.updated_at_ms));
        }
        let change = events
            .iter()
            .find_map(|event| match &event.event {
                FeedPayload::Issue {
                    id,
                    revision,
                    status_change: Some(change),
                    ..
                } if id == &issue.id && *revision == issue.revision => Some(change.as_ref()),
                _ => None,
            })
            .expect("disposition must describe its status change");
        assert_eq!(
            change.from_step.as_ref().map(|step| &step.id),
            source.workflow_step_id.as_ref().map(ToString::to_string).as_ref()
        );
        let step = change
            .to_step
            .as_ref()
            .expect("disposition must record its workflow step");
        assert_eq!(step.id, expected_step);
        assert_eq!(step.name, name);
    }
    Ok(())
}

#[tokio::test]
async fn triage_workflow_private_decisions_do_not_interrupt_the_issue_feed() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    store
        .mutate_board(
            BOARD,
            &who,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let reader = reviewer("reader");
    grant(&store, &reader, "reader", &[Permission::Read]).await?;
    store.save_issue_form(BOARD, &who, 0, form(vec![])).await?;
    let first = intake(&store, &BTreeMap::new(), "first").await?;
    let entry = first.triage_entry.unwrap();
    store
        .decline_triage_entry(BOARD, &who, &entry.id, entry.revision, "Private decision", None)
        .await?;
    let second = intake(&store, &BTreeMap::new(), "second").await?;
    let events = Feed::new(&store)
        .read(BOARD, &reader.access, None, &EventFilter::default(), 64)
        .await?;
    let ids = events
        .iter()
        .filter_map(|event| match &event.event {
            FeedPayload::Issue { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(ids, [first.issue.id.as_str(), second.issue.id.as_str()]);
    Ok(())
}
