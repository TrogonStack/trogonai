#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::issue::FieldValue;
use board_domain::issue_catalog::{CatalogEntry, Definition, FieldRule};

use anyhow::Result;
use board_domain::{
    board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal},
    issue::{IssueChange, IssueError, IssueStatus, NewIssue},
};
use board_runtime::{
    Store,
    access::Caller,
    issue_relationships::BoardCallers,
    issues::suggestions::{Action, CloseReason, Command, Confidence, Proposal, State, Suggestion},
};
use std::collections::BTreeSet;
const BOARD: &str = "brd_01jd0000000000000000000000";

struct Scope(Caller);
#[tokio::test]
async fn typed_field_suggestions_follow_catalog_changes_and_dismiss_leaves_the_issue_alone() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller("owner");
    store
        .mutate_board(
            BOARD,
            &owner.0,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let issue = store.create_issue(BOARD, &owner.0, issue(), None).await?;
    let entry = CatalogEntry {
        id: "impact".into(),
        name: "Impact".into(),
        description: String::new(),
        revision: 0,
        definition: Definition::Field(FieldRule::Number {
            minimum: Some(0.0),
            maximum: Some(10.0),
        }),
    };
    store
        .change_issue_metadata(BOARD, &owner.0, &entry.id, 0, Some(entry.clone()))
        .await?;
    let propose_value = |value| {
        proposal(Action::AddField {
            name: "Impact".into(),
            value: FieldValue::Number(value),
        })
    };
    assert!(command(&store, &owner, propose_value(11.0), None).await.is_err());
    let first = command(&store, &owner, propose_value(3.0), None).await?;
    assert!(board_domain::identifiers::valid_prefixed_ulid(&first.id, "sug_"));
    for invalid in [
        Command::Approve(issue.id.clone()),
        Command::Dismiss(first.id[4..].into()),
    ] {
        let error = command(&store, &owner, invalid, None).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<IssueError>(),
            Some(IssueError::Invalid("suggestion id"))
        ));
    }
    let next = command(&store, &owner, propose_value(6.0), None).await?;
    assert_eq!(
        store
            .list_issue_suggestions(BOARD, &owner, "1", Some(State::Replaced), Some("add_field"))
            .await?[0]
            .id,
        first.id
    );
    let dismissed = command(&store, &owner, Command::Dismiss(next.id), Some("dismiss-field")).await?;
    assert_eq!(dismissed.state, State::Dismissed);
    assert_eq!(dismissed.issue_event_revision, None);
    assert_eq!(store.get_issue(BOARD, &owner.0, "1").await?, issue);
    let approve = command(&store, &owner, propose_value(5.0), None).await?;
    command(&store, &owner, Command::Approve(approve.id), None).await?;
    assert_eq!(
        store.get_issue(BOARD, &owner.0, "1").await?.data.fields["Impact"],
        FieldValue::Number(5.0)
    );
    let last = command(&store, &owner, propose_value(8.0), None).await?;
    store.change_issue_metadata(BOARD, &owner.0, &entry.id, 1, None).await?;
    assert_eq!(
        store
            .list_issue_suggestions(BOARD, &owner, "1", Some(State::Invalidated), None)
            .await?[0]
            .id,
        last.id
    );
    assert!(command(&store, &owner, Command::Approve(last.id), None).await.is_err());
    Ok(())
}

impl BoardCallers for Scope {
    async fn caller(&self, board: &str) -> Result<Option<Caller>> {
        Ok((board == BOARD).then(|| self.0.clone()))
    }
}
fn caller(id: &str) -> Scope {
    Scope(Caller {
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
        access: AccessContext {
            github: None,
            principal: Principal::Person(id.to_owned().try_into().unwrap()),
            groups: BTreeSet::new(),
            role_cap: [
                Permission::Read,
                Permission::Post,
                Permission::Label,
                Permission::Manage,
            ]
            .into(),
            delegated_cap: None,
        },
    })
}
fn issue() -> NewIssue {
    NewIssue {
        tenant: Default::default(),
        channel: "eng".parse().unwrap(),
        title: "Review".into(),
        body: String::new(),
        status: Default::default(),
        assignees: Default::default(),
        labels: Default::default(),
        issue_type: None,
        milestone: None,
        fields: Default::default(),
    }
}
fn proposal(action: Action) -> Command {
    Command::Propose(Proposal {
        action,
        rationale: Some("review".into()),
        confidence: Some(Confidence::High),
    })
}
async fn command(store: &Store, caller: &Scope, action: Command, key: Option<&str>) -> Result<Suggestion> {
    store
        .change_issue_suggestion(BOARD, caller, "1", action, key, async |_, id| {
            anyhow::ensure!(id == "worker", "ineligible");
            Ok(true)
        })
        .await
}

#[tokio::test]
async fn suggestion_permissions_competition_manual_changes_and_operator_retry_survive_restart() -> Result<()> {
    let broker = common::Server::start_restartable().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller("owner");
    let reviewer = caller("reviewer");
    let outsider = caller("outsider");
    store
        .mutate_board(
            BOARD,
            &owner.0,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    store
        .mutate_board(
            BOARD,
            &owner.0,
            BoardAction::Grant(Grant {
                id: "reviewer".into(),
                pattern: "*".to_owned().try_into()?,
                grantee: Grantee::Individual(reviewer.0.access.principal.clone()),
                permissions: [Permission::Read, Permission::Label].into(),
            }),
        )
        .await?;
    store.create_issue(BOARD, &owner.0, issue(), None).await?;
    let change = proposal(Action::SetType("Bug".into()));
    assert!(command(&store, &outsider, change.clone(), None).await.is_err());
    let first = command(&store, &reviewer, change.clone(), Some("proposal")).await?;
    let other = command(&store, &owner, proposal(Action::SetType("Task".into())), None).await?;
    assert!(
        command(&store, &reviewer, Command::Approve(first.id.clone()), None)
            .await
            .is_err()
    );
    let approved = command(&store, &owner, Command::Approve(first.id.clone()), Some("approval")).await?;
    assert_eq!(approved.issue_event_revision, Some(2));
    assert_eq!(approved.state, State::Approved);
    let mut capped_owner = caller("owner");
    capped_owner.0.access.role_cap = [Permission::Read, Permission::Label].into();
    assert!(
        command(
            &store,
            &capped_owner,
            Command::Approve(first.id.clone()),
            Some("approval")
        )
        .await
        .is_err()
    );
    assert_eq!(
        store
            .list_issue_suggestions(BOARD, &owner, "1", Some(State::Dismissed), None)
            .await?[0]
            .id,
        other.id
    );
    assert!(
        store
            .list_issue_suggestions(BOARD, &outsider, "1", None, None)
            .await
            .is_err()
    );
    assert_eq!(
        store.get_issue(BOARD, &owner.0, "1").await?.data.issue_type.as_deref(),
        Some("Bug")
    );

    let add = command(&store, &owner, proposal(Action::AddLabel("triage".into())), None).await?;
    store
        .update_issue(
            BOARD,
            &owner.0,
            "1",
            None,
            vec![IssueChange::Title("Discuss".into())],
            None,
        )
        .await?;
    assert_eq!(
        store
            .list_issue_suggestions(BOARD, &owner, "1", Some(State::Pending), None)
            .await?[0]
            .id,
        add.id
    );
    let manual = store
        .update_issue(
            BOARD,
            &owner.0,
            "1",
            None,
            vec![IssueChange::Labels(["triage".into()].into())],
            None,
        )
        .await?;
    let applied = store
        .list_issue_suggestions(BOARD, &owner, "1", Some(State::Applied), None)
        .await?;
    assert_eq!(applied[0].issue_event_revision, Some(manual.revision));

    let wanted = command(&store, &owner, proposal(Action::AddAssignee("worker".into())), None).await?;
    assert!(
        store
            .change_issue_suggestion(
                BOARD,
                &owner,
                "1",
                Command::Approve(wanted.id.clone()),
                None,
                async |_, _| anyhow::bail!("no longer eligible")
            )
            .await
            .is_err()
    );
    command(&store, &owner, Command::Approve(wanted.id), None).await?;
    assert_eq!(
        store.get_issue(BOARD, &owner.0, "1").await?.data.status,
        IssueStatus::InProgress
    );

    let race = command(&store, &reviewer, proposal(Action::AddLabel("urgent".into())), None).await?;
    let before = store.get_issue(BOARD, &owner.0, "1").await?;
    let (accept, reject) = tokio::join!(
        command(&store, &reviewer, Command::Approve(race.id.clone()), Some("accept")),
        command(&store, &owner, Command::Dismiss(race.id.clone()), Some("reject"))
    );
    assert_ne!(accept.is_ok(), reject.is_ok());
    let after = store.get_issue(BOARD, &owner.0, "1").await?;
    assert_eq!(after.revision, before.revision + u64::from(accept.is_ok()));
    assert_eq!(after.data.labels.contains("urgent"), accept.is_ok());

    drop(store);
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    assert_eq!(command(&store, &reviewer, change, Some("proposal")).await?, first);
    assert_eq!(
        command(&store, &owner, Command::Approve(first.id), Some("approval")).await?,
        approved
    );
    assert!(
        command(
            &store,
            &reviewer,
            proposal(Action::AddLabel("new".into())),
            Some("proposal")
        )
        .await
        .unwrap_err()
        .is::<IssueError>()
    );
    Ok(())
}

#[tokio::test]
async fn duplicate_suggestion_rechecks_graph_before_creating_the_ordinary_close_event() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller("owner");
    store
        .mutate_board(
            BOARD,
            &owner.0,
            BoardAction::Create {
                name: "Engineering".into(),
            },
        )
        .await?;
    let first = store.create_issue(BOARD, &owner.0, issue(), None).await?;
    let second = store.create_issue(BOARD, &owner.0, issue(), None).await?;
    let suggestion = command(
        &store,
        &owner,
        proposal(Action::CloseIssue(CloseReason::Duplicate("2".into()))),
        None,
    )
    .await?;
    store
        .update_issue(
            BOARD,
            &owner.0,
            "2",
            None,
            vec![IssueChange::Status(IssueStatus::Duplicate { canonical: first.id })],
            None,
        )
        .await?;
    let command_to_run = Command::Approve(suggestion.id.clone());
    assert!(matches!(
        command(&store, &owner, command_to_run.clone(), None)
            .await
            .unwrap_err()
            .downcast_ref::<IssueError>(),
        Some(IssueError::DuplicateCycle)
    ));
    assert!(store.get_issue(BOARD, &owner.0, "1").await?.is_open());
    store
        .update_issue(
            BOARD,
            &owner.0,
            "2",
            None,
            vec![IssueChange::Status(IssueStatus::Backlog)],
            None,
        )
        .await?;
    let approved = command(&store, &owner, command_to_run, None).await?;
    assert_eq!(
        store.get_issue(BOARD, &owner.0, "1").await?.data.status,
        IssueStatus::Duplicate { canonical: second.id }
    );
    assert_eq!(approved.issue_event_revision, Some(2));
    Ok(())
}
