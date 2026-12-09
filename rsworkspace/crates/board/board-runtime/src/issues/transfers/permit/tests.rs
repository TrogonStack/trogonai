use super::*;
use crate::{access::Caller, test_support::Server};
use board_domain::{
    board::{BoardAction, BoardError, ChannelPattern, Grant, GrantCan, GrantChange, Grantee, Permission, Principal},
    issue::{IssueStatus, NewIssue},
};
use tokio::sync::Barrier;

const BOARD: &str = "brd-01jd0000000000000000000051";
const SOURCE: &str = "brd-01jd0000000000000000000050";

fn person(name: &str) -> Caller {
    Caller {
        access: AccessContext {
            principal: Principal::Person(name.to_owned().try_into().unwrap()),
            github: None,
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        profile: None,
        can_create_board: true,
    }
}

#[derive(Clone, Copy)]
enum Mutation {
    RevokeAndReplace,
    Narrow,
    Override,
    NewGroup,
}

async fn exercise_pending(mutation: Mutation) -> Result<()> {
    let broker = Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let manager = person("manager");
    let author = person("author");
    store
        .mutate_board(
            BOARD,
            &manager,
            BoardAction::Create {
                name: "destination".into(),
            },
        )
        .await?;
    let grant = Grant {
        id: "writers".into(),
        grantee: if matches!(mutation, Mutation::NewGroup) {
            Grantee::Everyone
        } else {
            Grantee::Individual(author.access.principal.clone())
        },
        pattern: ChannelPattern::Everywhere,
        permissions: [Permission::Read, Permission::Post].into(),
    };
    store
        .mutate_board(BOARD, &manager, BoardAction::Grant(grant.clone()))
        .await?;
    store
        .mutate_board(SOURCE, &manager, BoardAction::Create { name: "source".into() })
        .await?;
    let issue = store
        .create_issue(
            SOURCE,
            &manager,
            NewIssue {
                title: "move".into(),
                channel: "dev".parse()?,
                body: String::new(),
                status: IssueStatus::Todo,
                labels: Default::default(),
                assignees: Default::default(),
                fields: Default::default(),
                issue_type: None,
                milestone: None,
                tenant: Default::default(),
            },
            None,
        )
        .await?;
    let identity = |key: &str| {
        TransferIdentity::new(
            IssueLocation {
                board: SOURCE.into(),
                id: issue.id.clone(),
                number: issue.number,
            },
            BOARD,
            author.actor(),
            key,
            None,
        )
    };
    let lock = TransferLock::new(identity("first")?, issue.clone(), SOURCE, issue.number, 10)?;
    let other = TransferLock::new(identity("second")?, issue.clone(), SOURCE, issue.number, 10)?;
    store.acquire_transfer_permit(&lock, &author.access).await?;
    let barrier = Barrier::new(2);
    let (pending, permit_state) = tokio::join!(
        async {
            barrier.wait().await;
            match mutation {
                Mutation::RevokeAndReplace => store
                    .mutate_board(
                        BOARD,
                        &manager,
                        BoardAction::Revoke {
                            grant_id: grant.id.clone(),
                        },
                    )
                    .await
                    .map(|_| ()),
                Mutation::Narrow => store
                    .mutate_grants(
                        BOARD,
                        &manager,
                        GrantChange::Update {
                            id: grant.id.clone(),
                            add: Vec::new(),
                            remove: Vec::new(),
                            can: Some(
                                [(ChannelPattern::Everywhere, GrantCan::Explicit(vec![Permission::Read]))].into(),
                            ),
                        },
                        None,
                        false,
                    )
                    .await
                    .map(|_| ()),
                Mutation::Override | Mutation::NewGroup => store
                    .mutate_board(
                        BOARD,
                        &manager,
                        BoardAction::Grant(Grant {
                            id: "specific".into(),
                            grantee: if matches!(mutation, Mutation::NewGroup) {
                                Grantee::Group("reviewers".into())
                            } else {
                                grant.grantee.clone()
                            },
                            pattern: if matches!(mutation, Mutation::NewGroup) {
                                ChannelPattern::Everywhere
                            } else {
                                ChannelPattern::Exact(issue.data.channel.clone())
                            },
                            permissions: [Permission::Read].into(),
                            ..grant.clone()
                        }),
                    )
                    .await
                    .map(|_| ()),
            }
        },
        async {
            barrier.wait().await;
            store.reconcile_transfer_permits(BOARD, 9).await
        }
    );
    permit_state?;
    assert!(matches!(
        pending.unwrap_err().downcast_ref::<BoardError>(),
        Some(BoardError::AuthorizationChangePending(1))
    ));
    if matches!(mutation, Mutation::RevokeAndReplace) {
        let replacement = Grant {
            permissions: [Permission::Read].into(),
            ..grant
        };
        let error = store
            .mutate_board(BOARD, &manager, BoardAction::Grant(replacement))
            .await
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<BoardError>(),
            Some(BoardError::AuthorizationChangePending(2))
        ));
    }
    let contenders = (0..8).map(|_| store.acquire_transfer_permit(&other, &author.access));
    for result in futures_util::future::join_all(contenders).await {
        assert!(matches!(
            result.unwrap_err().downcast_ref::<PermitError>(),
            Some(PermitError::Denied)
        ));
    }
    // A fresh driver resumes after the durable rejection but before release.
    let (_, position) = store.issue_book_at(BOARD).await?;
    let reject = TransferCommand::Reject(TransferRejection::abandoned(
        lock.identity.clone(),
        lock.deadline_ms,
        10,
    )?);
    assert_eq!(
        commit_transfer_at(&store, BOARD, &author.actor(), reject, position).await?,
        Some(true)
    );
    drop(store);
    let first = Store::open(js.clone()).await?;
    let second = Store::open(js).await?;
    let barrier = Barrier::new(2);
    tokio::try_join!(
        async {
            barrier.wait().await;
            first.reconcile_transfer_permits(BOARD, 10).await
        },
        async {
            barrier.wait().await;
            second.reconcile_transfer_permits(BOARD, 10).await
        }
    )?;
    let final_state = first.board_state(BOARD).await?;
    assert_eq!(final_state.pending_changes().count(), 0);
    assert_eq!(final_state.outstanding_transfer_permits().count(), 0);
    let mut final_caller = author.access.clone();
    if matches!(mutation, Mutation::NewGroup) {
        assert!(
            final_state
                .resolve(&final_caller, &issue.data.channel)
                .permissions
                .contains(&Permission::Post)
        );
        final_caller.groups.insert("reviewers".into());
    }
    assert!(
        !final_state
            .resolve(&final_caller, &issue.data.channel)
            .permissions
            .contains(&Permission::Post)
    );
    Ok(())
}

#[tokio::test]
async fn pending_revoke_then_create_drains_in_order_after_restart() -> Result<()> {
    exercise_pending(Mutation::RevokeAndReplace).await
}

#[tokio::test]
async fn a_grant_update_cannot_remove_post_while_a_transfer_holds_access() -> Result<()> {
    exercise_pending(Mutation::Narrow).await
}

#[tokio::test]
async fn a_more_specific_grant_cannot_remove_access_while_a_transfer_holds_it() -> Result<()> {
    exercise_pending(Mutation::Override).await
}

#[tokio::test]
async fn newly_referenced_group_shadowing_everyone_waits_for_a_durable_decision() -> Result<()> {
    exercise_pending(Mutation::NewGroup).await
}
