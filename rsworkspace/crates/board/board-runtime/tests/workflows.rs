#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use anyhow::Result;
use board_domain::board::{AccessContext, BoardAction, Permission, Principal};
use board_domain::issue::{IssueChange, IssueStatus, NewIssue};
use board_domain::issue_book::TransferReceipt;
use board_domain::workflow::{WorkflowError, WorkflowIntent};
use board_domain::workflow_step::{WorkflowBaseStatus, WorkflowStepId};
use board_runtime::Store;
use board_runtime::access::Caller;
use board_runtime::feed::{EventFilter, Feed, FeedPayload};
use board_runtime::issue_relationships::BoardCallers;
#[cfg(feature = "test-support")]
use board_runtime::issues::transfers::test_hook::{CrashAfter, INTERRUPT};

const A: &str = "brd-01jd0000000000000000000100";
const B: &str = "brd-01jd0000000000000000000101";

struct Credentials(Caller, Option<&'static str>);

impl BoardCallers for Credentials {
    async fn caller(&self, board: &str) -> Result<Option<Caller>> {
        Ok(self.1.is_none_or(|only| board == only).then(|| self.0.clone()))
    }
}

fn caller(id: &str, permissions: impl IntoIterator<Item = Permission>) -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person(id.to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: permissions.into_iter().collect(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        profile: None,
        can_create_board: true,
    }
}

fn owner() -> Caller {
    caller("owner", [Permission::Read, Permission::Manage, Permission::Post])
}

fn step(value: &str) -> WorkflowStepId {
    WorkflowStepId::parse(value).unwrap()
}

fn data(title: &str, status: IssueStatus) -> NewIssue {
    NewIssue {
        tenant: Default::default(),
        channel: "eng".parse().unwrap(),
        title: title.into(),
        body: String::new(),
        status,
        assignees: Default::default(),
        labels: Default::default(),
        issue_type: None,
        milestone: None,
        fields: Default::default(),
    }
}

async fn boards(store: &Store, who: &Caller) -> Result<()> {
    for board in [A, B] {
        store
            .mutate_board(board, who, BoardAction::Create { name: board.into() })
            .await?;
    }
    Ok(())
}

async fn add_step(
    store: &Store,
    who: &Caller,
    board: &str,
    revision: u64,
    id: &str,
    name: &str,
    position: u32,
) -> Result<board_domain::workflow::Workflow> {
    store
        .change_workflow(
            board,
            who,
            revision,
            WorkflowIntent::CreateStep {
                step_id: step(id),
                name: name.into(),
                base_status: WorkflowBaseStatus::InProgress,
                position: Some(position),
                make_default: false,
            },
        )
        .await
}

#[tokio::test]
async fn workflow_steps_keep_status_history_and_started_time() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    boards(&store, &who).await?;

    let workflow = store.board_workflow(A, &who).await?;
    assert_eq!(workflow.revision, 0);
    assert_eq!(workflow.active_steps().len(), 7);
    add_step(&store, &who, A, 0, "wfs-investigating", "Investigating", 3).await?;
    let workflow = add_step(&store, &who, A, 1, "wfs-implementing", "Implementing", 4).await?;
    assert_eq!(workflow.revision, 2);

    let issue = store
        .create_issue(A, &who, data("Started", IssueStatus::InProgress), Some("create"))
        .await?;
    assert_eq!(issue.data.status, IssueStatus::InProgress);
    assert_eq!(issue.workflow_step_id, Some(step("wfs-in-progress")));
    let started_at = issue.started_at_ms;
    assert!(started_at.is_some());

    let investigating = store
        .update_issue(
            A,
            &who,
            &issue.id,
            Some(issue.revision),
            vec![IssueChange::WorkflowStep(step("wfs-investigating"))],
            None,
        )
        .await?;
    assert_eq!(investigating.data.status, IssueStatus::InProgress);
    assert_eq!(investigating.workflow_step_id, Some(step("wfs-investigating")));
    assert_eq!(investigating.started_at_ms, started_at);

    let implementing = store
        .update_issue(
            A,
            &who,
            &investigating.id,
            Some(investigating.revision),
            vec![IssueChange::WorkflowStep(step("wfs-implementing"))],
            None,
        )
        .await?;
    assert_eq!(implementing.data.status, IssueStatus::InProgress);
    assert_eq!(implementing.started_at_ms, started_at);

    let filter = EventFilter {
        kinds: ["issue.status_changed".into()].into(),
        ..Default::default()
    };
    let events = Feed::new(&store).read(A, &who.access, None, &filter, 64).await?;
    let changes = events
        .iter()
        .filter_map(|event| match &event.event {
            FeedPayload::Issue {
                status_change: Some(change),
                ..
            } => Some(change.as_ref()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let step_change = changes.last().unwrap();
    assert_eq!(step_change.from.as_ref().unwrap().id, 3);
    assert_eq!(step_change.to.id, 3);
    assert_eq!(step_change.from_step.as_ref().unwrap().name, "Investigating");
    assert_eq!(step_change.to_step.as_ref().unwrap().name, "Implementing");

    store
        .change_workflow(
            A,
            &who,
            2,
            WorkflowIntent::UpdateStep {
                step_id: step("wfs-investigating"),
                name: Some("Research".into()),
                position: None,
                make_default: false,
            },
        )
        .await?;
    let replay = Feed::new(&store).read(A, &who.access, None, &filter, 64).await?;
    let recorded = replay
        .iter()
        .find_map(|event| match &event.event {
            FeedPayload::Issue {
                status_change: Some(change),
                ..
            } if change
                .from_step
                .as_ref()
                .is_some_and(|step| step.id == "wfs-investigating") =>
            {
                Some(change.from_step.as_ref().unwrap().name.clone())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(recorded, "Investigating");

    let review = store
        .update_issue(
            A,
            &who,
            &implementing.id,
            Some(implementing.revision),
            vec![IssueChange::Status(IssueStatus::InReview)],
            None,
        )
        .await?;
    assert_eq!(review.workflow_step_id, Some(step("wfs-in-review")));
    assert_eq!(review.started_at_ms, started_at);

    let back = store
        .update_issue(
            A,
            &who,
            &review.id,
            Some(review.revision),
            vec![IssueChange::Status(IssueStatus::InProgress)],
            None,
        )
        .await?;
    assert_eq!(back.workflow_step_id, Some(step("wfs-in-progress")));
    assert_eq!(back.started_at_ms, started_at);
    Ok(())
}

#[tokio::test]
async fn retirement_reassigns_issues_and_rejects_stale_counts() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    boards(&store, &who).await?;
    add_step(&store, &who, A, 0, "wfs-investigating", "Investigating", 3).await?;
    add_step(&store, &who, A, 1, "wfs-implementing", "Implementing", 4).await?;
    let issue = store
        .create_issue(A, &who, data("Custom", IssueStatus::InProgress), Some("create"))
        .await?;
    let issue = store
        .update_issue(
            A,
            &who,
            &issue.id,
            Some(issue.revision),
            vec![IssueChange::WorkflowStep(step("wfs-investigating"))],
            None,
        )
        .await?;
    let started_at = issue.started_at_ms;
    let workflow = store
        .change_workflow(
            A,
            &who,
            2,
            WorkflowIntent::SetReference {
                reference_id: "github-rule-1".into(),
                kind: "rule".into(),
                step_id: step("wfs-investigating"),
            },
        )
        .await?;
    assert_eq!(workflow.revision, 3);
    let error = store
        .change_workflow(
            A,
            &who,
            2,
            WorkflowIntent::RetireStep {
                step_id: step("wfs-investigating"),
                replacement_id: Some(step("wfs-implementing")),
                confirmed_issue_count: 1,
                confirmed_rule_count: 1,
            },
        )
        .await
        .unwrap_err();
    assert!(
        error.chain().any(|cause| matches!(
            cause.downcast_ref::<WorkflowError>(),
            Some(WorkflowError::RevisionConflict)
        )),
        "{error:?}"
    );

    let workflow = store
        .change_workflow(
            A,
            &who,
            3,
            WorkflowIntent::RetireStep {
                step_id: step("wfs-investigating"),
                replacement_id: Some(step("wfs-implementing")),
                confirmed_issue_count: 1,
                confirmed_rule_count: 1,
            },
        )
        .await?;
    assert_eq!(workflow.references["github-rule-1"].step_id, step("wfs-implementing"));
    assert!(workflow.step(&step("wfs-investigating")).unwrap().retired);
    let moved = store.get_issue(A, &who, &issue.id).await?;
    assert_eq!(moved.workflow_step_id, Some(step("wfs-implementing")));
    assert_eq!(moved.data.status, IssueStatus::InProgress);
    assert_eq!(moved.started_at_ms, started_at);

    drop(store);
    let store = Store::open(broker.jetstream().await).await?;
    let rebuilt = store.board_workflow(A, &who).await?;
    assert_eq!(rebuilt.revision, 4);
    assert!(rebuilt.step(&step("wfs-investigating")).unwrap().retired);
    let moved = store.get_issue(A, &who, &issue.id).await?;
    assert_eq!(moved.workflow_step_id, Some(step("wfs-implementing")));
    Ok(())
}

#[tokio::test]
async fn transfer_maps_stable_steps_and_requires_explicit_resolution() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    boards(&store, &who).await?;
    add_step(&store, &who, A, 0, "wfs-investigating", "Investigating", 3).await?;
    add_step(&store, &who, B, 0, "wfs-investigating", "Investigating", 3).await?;
    let issue = store
        .create_issue(A, &who, data("Transfer", IssueStatus::InProgress), Some("create"))
        .await?;
    let issue = store
        .update_issue(
            A,
            &who,
            &issue.id,
            Some(issue.revision),
            vec![IssueChange::WorkflowStep(step("wfs-investigating"))],
            None,
        )
        .await?;
    let started_at = issue.started_at_ms;
    let callers = Credentials(who.clone(), None);
    let receipt: TransferReceipt = store
        .transfer_issue(A, &callers, &issue.id, B, Some(issue.revision), "map")
        .await?;
    assert_eq!(receipt.destination.board, B);
    let moved = store.get_issue(B, &who, &receipt.destination.id).await?;
    assert_eq!(moved.workflow_step_id, Some(step("wfs-investigating")));
    assert_eq!(moved.started_at_ms, started_at);

    store
        .change_workflow(
            B,
            &who,
            1,
            WorkflowIntent::CreateStep {
                step_id: step("wfs-conflict"),
                name: "Conflict".into(),
                base_status: WorkflowBaseStatus::InReview,
                position: Some(4),
                make_default: false,
            },
        )
        .await?;
    store
        .change_workflow(
            A,
            &who,
            1,
            WorkflowIntent::CreateStep {
                step_id: step("wfs-conflict"),
                name: "Conflict".into(),
                base_status: WorkflowBaseStatus::InProgress,
                position: Some(4),
                make_default: false,
            },
        )
        .await?;
    let source = store
        .create_issue(A, &who, data("Other", IssueStatus::InProgress), Some("create-a"))
        .await?;
    let source = store
        .update_issue(
            A,
            &who,
            &source.id,
            Some(source.revision),
            vec![IssueChange::WorkflowStep(step("wfs-conflict"))],
            None,
        )
        .await?;
    let error = store
        .transfer_issue(A, &callers, &source.id, B, Some(source.revision), "ambiguous")
        .await
        .unwrap_err();
    assert!(
        error.chain().any(|cause| matches!(
            cause.downcast_ref::<board_domain::issue::IssueError>(),
            Some(board_domain::issue::IssueError::Invalid("transfer workflow mapping"))
        )),
        "{error:?}"
    );

    let resolved = store
        .transfer_issue_to_step(
            A,
            &callers,
            &source.id,
            board_runtime::issues::transfers::TransferDestination::with_step(B, Some("wfs-in-progress")),
            Some(source.revision),
            "resolved",
        )
        .await?;
    let moved = store.get_issue(B, &who, &resolved.destination.id).await?;
    assert_eq!(moved.workflow_step_id, Some(step("wfs-in-progress")));
    Ok(())
}

#[tokio::test]
async fn workflow_writes_require_board_management() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    boards(&store, &who).await?;
    let reader = caller("reader", [Permission::Read, Permission::Post]);
    store
        .mutate_board(
            A,
            &who,
            BoardAction::Grant(board_domain::board::Grant {
                id: "reader-eng".into(),
                pattern: "eng".to_owned().try_into()?,
                grantee: board_domain::board::Grantee::Individual(reader.access.principal.clone()),
                permissions: [Permission::Read, Permission::Post].into(),
            }),
        )
        .await?;
    assert!(store.board_workflow(A, &reader).await.is_ok());
    assert!(!store.can_edit_board_workflow(A, &reader).await?);
    let error = store
        .change_workflow(
            A,
            &reader,
            0,
            WorkflowIntent::CreateStep {
                step_id: step("wfs-nope"),
                name: "Nope".into(),
                base_status: WorkflowBaseStatus::Todo,
                position: Some(1),
                make_default: false,
            },
        )
        .await
        .unwrap_err();
    assert!(
        error.chain().any(|cause| matches!(
            cause.downcast_ref::<board_runtime::access::AccessError>(),
            Some(board_runtime::access::AccessError::Denied)
        )),
        "{error:?}"
    );
    Ok(())
}

#[tokio::test]
async fn custom_duplicate_steps_require_a_visible_target() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    boards(&store, &who).await?;
    store
        .change_workflow(
            A,
            &who,
            0,
            WorkflowIntent::CreateStep {
                step_id: step("wfs-duplicate-review"),
                name: "Duplicate review".into(),
                base_status: WorkflowBaseStatus::Duplicate,
                position: Some(7),
                make_default: true,
            },
        )
        .await?;
    let canonical = store
        .create_issue(A, &who, data("Canonical", IssueStatus::Todo), Some("canonical"))
        .await?;
    let issue = store
        .create_issue(A, &who, data("Duplicate", IssueStatus::InProgress), Some("duplicate"))
        .await?;

    let error = store
        .update_issue(
            A,
            &who,
            &issue.id,
            Some(issue.revision),
            vec![IssueChange::WorkflowStep(step("wfs-duplicate-review"))],
            None,
        )
        .await
        .unwrap_err();
    assert!(
        error.chain().any(|cause| matches!(
            cause.downcast_ref::<board_domain::issue::IssueError>(),
            Some(board_domain::issue::IssueError::Invalid(
                "a duplicate needs a canonical issue"
            ))
        )),
        "{error:?}"
    );

    let duplicate = store
        .update_issue(
            A,
            &who,
            &issue.id,
            Some(issue.revision),
            vec![
                IssueChange::Status(IssueStatus::Duplicate {
                    canonical: canonical.id.clone(),
                }),
                IssueChange::WorkflowStep(step("wfs-duplicate-review")),
            ],
            None,
        )
        .await?;
    assert_eq!(
        duplicate.data.status,
        IssueStatus::Duplicate {
            canonical: canonical.id.clone()
        }
    );
    assert_eq!(duplicate.workflow_step_id, Some(step("wfs-duplicate-review")));

    let legacy = store
        .create_issue(
            A,
            &who,
            data("Legacy duplicate", IssueStatus::InProgress),
            Some("legacy"),
        )
        .await?;
    let legacy = store
        .update_issue(
            A,
            &who,
            &legacy.id,
            Some(legacy.revision),
            vec![IssueChange::Status(IssueStatus::Duplicate {
                canonical: canonical.id.clone(),
            })],
            None,
        )
        .await?;
    assert_eq!(legacy.workflow_step_id, Some(step("wfs-duplicate-review")));
    Ok(())
}

fn retire_investigating(confirmed_issue_count: u64) -> WorkflowIntent {
    WorkflowIntent::RetireStep {
        step_id: step("wfs-investigating"),
        replacement_id: Some(step("wfs-in-progress")),
        confirmed_issue_count,
        confirmed_rule_count: 0,
    }
}

#[tokio::test]
async fn retirement_guard_requires_visibility_of_every_affected_issue() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    boards(&store, &who).await?;
    add_step(&store, &who, A, 0, "wfs-investigating", "Investigating", 3).await?;
    let editor = caller("editor", [Permission::Manage, Permission::Read]);
    for (id, pattern, grantee) in [("editor-all", "*", &editor), ("owner-eng", "eng", &who)] {
        store
            .mutate_board(
                A,
                &who,
                BoardAction::Grant(board_domain::board::Grant {
                    id: id.into(),
                    pattern: pattern.to_owned().try_into()?,
                    grantee: board_domain::board::Grantee::Individual(grantee.access.principal.clone()),
                    permissions: grantee.access.role_cap.clone(),
                }),
            )
            .await?;
    }
    let issue = store
        .create_issue_at_step(
            A,
            &who,
            data("Private", IssueStatus::InProgress),
            step("wfs-investigating"),
            None,
        )
        .await?;
    assert!(store.can_edit_board_workflow(A, &editor).await?);
    let (_, visible) = store.board_workflow_with_usage(A, &editor).await?;
    assert_eq!(visible["wfs-investigating"], 0);
    for count in [0, 1] {
        let error = store
            .change_workflow(A, &editor, 1, retire_investigating(count))
            .await
            .unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<board_runtime::access::AccessError>(),
                Some(board_runtime::access::AccessError::Denied)
            ),
            "private membership must be checked before reporting or accepting counts: {error:#}"
        );
    }
    assert_eq!(store.board_workflow(A, &who).await?.revision, 1);
    let unchanged = store.get_issue(A, &who, &issue.id).await?;
    assert_eq!(unchanged.workflow_step_id, Some(step("wfs-investigating")));
    store.change_workflow(A, &who, 1, retire_investigating(1)).await?;
    Ok(())
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn retirement_guard_preserves_a_transfer_locked_issue_until_recovery() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    boards(&store, &who).await?;
    add_step(&store, &who, A, 0, "wfs-investigating", "Investigating", 3).await?;
    let issue = store
        .create_issue_at_step(
            A,
            &who,
            data("Transfer", IssueStatus::InProgress),
            step("wfs-investigating"),
            None,
        )
        .await?;
    let callers = Credentials(who.clone(), None);
    let transfer = || store.transfer_issue(A, &callers, &issue.id, B, None, "retire");
    let interrupted = INTERRUPT.scope(CrashAfter::SourceLock, transfer()).await.unwrap_err();
    assert!(interrupted.to_string().contains("simulated transfer interruption"));
    let error = store
        .change_workflow(A, &who, 1, retire_investigating(1))
        .await
        .expect_err("a retirement must not remap a transfer-locked issue");
    assert!(matches!(
        error.downcast_ref::<board_domain::issue::IssueError>(),
        Some(board_domain::issue::IssueError::TransferLocked { .. })
    ));
    assert_eq!(store.board_workflow(A, &who).await?.revision, 1);
    let receipt = transfer().await?;
    assert_eq!(receipt.destination.board, B);
    store.change_workflow(A, &who, 1, retire_investigating(0)).await?;
    Ok(())
}
