#![allow(clippy::unwrap_used)]

use anyhow::Result;
use board_domain::board::{AccessContext, BoardAction, Permission, Principal};
use board_domain::issue::{IssueStatus, NewIssue};
use board_domain::issue_relationships::{RelationshipAction, RelationshipCommand};

use super::*;
use crate::access::Caller;
use crate::issue_relationships::OneBoard;
use crate::relationship_graph::Guarded;
use crate::test_support::Server;

const BOARD: &str = "brd-01jd0000000000000000000070";
const DESTINATION: &str = "brd-01jd0000000000000000000071";

fn owner() -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("owner".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Manage, Permission::Post].into(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        profile: None,
        can_create_board: true,
    }
}

fn data(title: &str) -> NewIssue {
    NewIssue {
        title: title.into(),
        channel: "dev".parse().unwrap(),
        body: String::new(),
        status: IssueStatus::Todo,
        labels: Default::default(),
        assignees: Default::default(),
        fields: Default::default(),
        issue_type: None,
        milestone: None,
        tenant: Default::default(),
    }
}

#[tokio::test]
async fn a_parent_edit_landing_after_the_capture_fences_the_departure_until_it_is_recaptured() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    let callers = OneBoard {
        board: BOARD,
        caller: &who,
    };
    store
        .mutate_board(BOARD, &who, BoardAction::Create { name: BOARD.into() })
        .await?;
    let child = store.create_issue(BOARD, &who, data("Child"), None).await?;
    let old = store.create_issue(BOARD, &who, data("Old parent"), None).await?;
    let new = store.create_issue(BOARD, &who, data("New parent"), None).await?;
    let set_parent = |parent: &str| RelationshipAction::SetParent {
        parent: parent.into(),
        before: None,
    };
    store
        .change_scoped_relationship(BOARD, &callers, &child.id, set_parent(&old.id))
        .await?;

    let source_issue = format!("{BOARD}/{}", child.id);
    let destination_issue = format!("{DESTINATION}/{}", child.id);
    let (cursor, graph) = store
        .tenant_graph_at(store.stream().get_info().await?.state.last_sequence)
        .await?;
    let stale = TransferEdges::from_graph(&graph, &source_issue, &destination_issue);
    assert_eq!(stale.parent, Some(format!("{BOARD}/{}", old.id)));

    // An edit that passed its checks before the transfer lock lands after the capture.
    store
        .change_scoped_relationship(BOARD, &callers, &child.id, set_parent(&new.id))
        .await?;

    let departure = RelationshipCommand {
        event: relocated(&source_issue, &destination_issue),
    };
    assert!(
        matches!(
            store.commit_relationship_at(BOARD, "owner", &departure, cursor).await?,
            Guarded::Moved
        ),
        "a departure captured before the edit must not commit over it"
    );
    let depart = || {
        depart_and_capture(
            &store,
            BOARD,
            "owner",
            "transfer-test",
            &source_issue,
            &destination_issue,
        )
    };
    let edges = depart().await?;
    assert_eq!(edges.parent, Some(format!("{BOARD}/{}", new.id)));
    assert_eq!(depart().await?.to_proto(), edges.to_proto());
    Ok(())
}
