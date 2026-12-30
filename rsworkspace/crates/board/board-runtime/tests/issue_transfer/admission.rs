use board_domain::board::{ChannelPattern, Grant, Grantee};
use board_domain::thread::{ConversationAction, ConversationActionCase};
use board_domain::thread::{ThreadCommand, VercelTaskStart};
use board_runtime::access::AccessError;
#[cfg(feature = "test-support")]
use board_runtime::issues::transfers::test_hook::{CrashAfter, INTERRUPT};
use tokio::sync::Barrier;

use super::*;

#[tokio::test]
async fn enrollment_and_transfer_have_one_winner_on_the_source_thread() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let who = owner();
    let credentials = Credentials(who.clone(), None);
    boards(&store, &who).await?;
    for (key, action) in [
        ("attach", ThreadAction::AttachTask),
        (
            "handoff",
            ThreadAction::HandoffTask {
                assignee: "worker".into(),
            },
        ),
        (
            "vercel",
            ThreadAction::StartVercelTask {
                root: None,
                start: VercelTaskStart {
                    needs: Default::default(),
                    completed: Default::default(),
                    assignee: None,
                    claim: None,
                },
            },
        ),
    ] {
        let issue = store.create_issue(A, &who, data(key), None).await?;
        let command = ThreadCommand {
            thread_id: issue.thread_id.clone(),
            actor: who.actor(),
            actor_profile: None,
            actor_is_workload: false,
            idempotency_key: None,
            can_write_locked: false,
            action,
        };
        let barrier = Barrier::new(2);
        let (enrolled, moved) = tokio::join!(
            async {
                barrier.wait().await;
                store.thread(A, &command).await
            },
            async {
                barrier.wait().await;
                store
                    .transfer_issue(A, &credentials, &issue.id, B, Some(issue.revision), key)
                    .await
            }
        );
        assert_ne!(enrolled.is_ok(), moved.is_ok());
        if enrolled.is_ok() {
            let failure = moved.unwrap_err();
            assert!(matches!(
                failure.downcast_ref::<TransferError>(),
                Some(TransferError::Enrolled)
            ));
            let retried = store
                .transfer_issue(A, &credentials, &issue.id, B, Some(issue.revision), key)
                .await
                .unwrap_err();
            assert!(matches!(
                retried.downcast_ref::<TransferError>(),
                Some(TransferError::Enrolled)
            ));
            assert!(store.read_thread(A, &who, &issue.thread_id).await?.task().is_some());
        } else {
            assert!(store.read_thread(B, &who, &issue.thread_id).await?.task().is_none());
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_completed_revocation_cannot_precede_a_successful_arrival() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let other = Store::open(js.clone()).await?;
    let who = owner();
    let credentials = Credentials(who.clone(), None);
    boards(&store, &who).await?;
    let issue = store.create_issue(A, &who, data("race"), None).await?;
    let barrier = Barrier::new(2);
    let (moved, revoked) = tokio::join!(
        async {
            barrier.wait().await;
            store.transfer_issue(A, &credentials, &issue.id, B, None, "race").await
        },
        async {
            barrier.wait().await;
            other
                .mutate_board(
                    B,
                    &who,
                    BoardAction::Revoke {
                        grant_id: "creator".into(),
                    },
                )
                .await
        }
    );
    if let Err(error) = revoked {
        assert!(error.chain().any(|cause| matches!(
            cause.downcast_ref::<board_domain::board::BoardError>(),
            Some(board_domain::board::BoardError::AuthorizationChangePending(_))
        )));
        store.reconcile_issue_transfers().await?;
    }
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let mut arrival = None;
    let mut completed = None;
    for seq in 1..=stream.get_info().await?.state.last_sequence {
        let record = stream.get_raw_message(seq).await?;
        let kind = record.headers.get("Trogon-Event-Type").map(|kind| kind.as_str());
        match kind {
            Some("issue.transferred_in") => arrival = Some(seq),
            Some("trogonai.board.board.v1.Revoked" | "trogonai.board.board.v1.AuthorizationChangeCompleted") => {
                completed = Some(seq)
            }
            _ => {}
        }
    }
    assert_eq!(moved.is_ok(), arrival.is_some());
    let completed = completed.expect("revocation completes");
    assert!(arrival.is_none_or(|arrival| arrival < completed));
    Ok(())
}

#[tokio::test]
async fn locked_conversation_transfer_uses_the_callers_manager_permission_during_a_toggle() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let manager = owner();
    boards(&store, &manager).await?;
    for manages in [true, false] {
        let key = if manages { "manager-toggle" } else { "author-toggle" };
        let mut author = manager.clone();
        if !manages {
            author.access.role_cap.remove(&Permission::Manage);
        }
        let credentials = Credentials(author.clone(), None);
        let issue = store.create_issue(A, &author, data("lock toggle"), None).await?;
        let lock = ThreadAction::Collaborate(ConversationAction {
            action: Some(ConversationActionCase::Lock(Box::default())),
        });
        store.write_message(A, &manager, &issue.thread_id, None, lock).await?;
        if !manages {
            let denied = store
                .transfer_issue(A, &credentials, &issue.id, B, None, "while-locked")
                .await
                .unwrap_err();
            assert!(
                denied
                    .downcast_ref::<AccessError>()
                    .is_some_and(|error| matches!(error, AccessError::Denied))
            );
        }
        let barrier = Barrier::new(2);
        let (moved, unlocked) = tokio::join!(
            async {
                barrier.wait().await;
                store.transfer_issue(A, &credentials, &issue.id, B, None, key).await
            },
            async {
                barrier.wait().await;
                store
                    .write_message(
                        A,
                        &manager,
                        &issue.thread_id,
                        None,
                        ThreadAction::Collaborate(ConversationAction {
                            action: Some(ConversationActionCase::Unlock(Box::default())),
                        }),
                    )
                    .await
            }
        );
        match moved {
            Ok(receipt) => {
                assert_eq!(receipt.destination.id, issue.id);
                assert!(manages || unlocked.is_ok());
            }
            Err(error) => {
                assert!(!manages);
                assert!(
                    error
                        .downcast_ref::<AccessError>()
                        .is_some_and(|error| matches!(error, AccessError::Denied))
                );
            }
        }
    }
    Ok(())
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn simultaneous_resumes_replay_admission_fence_and_durable_acceptance() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let who = owner();
    boards(&store, &who).await?;
    let credentials = Credentials(who.clone(), None);
    for (key, point) in [
        ("lock", CrashAfter::SourceLock),
        ("admission", CrashAfter::SourceAdmission),
        ("fence", CrashAfter::ThreadFence),
        ("decision", CrashAfter::DestinationDecision),
    ] {
        let issue = store.create_issue(A, &who, data(key), None).await?;
        let error = INTERRUPT
            .scope(point, store.transfer_issue(A, &credentials, &issue.id, B, None, key))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("simulated transfer interruption"),
            "{error:#}"
        );
        let first = Store::open(js.clone()).await?;
        let second = Store::open(js.clone()).await?;
        if point == CrashAfter::SourceLock {
            first.reconcile_issue_transfers().await?;
        }
        let barrier = Barrier::new(2);
        if point == CrashAfter::DestinationDecision {
            assert_eq!(first.board_state(B).await?.outstanding_transfer_permits().count(), 1);
            tokio::try_join!(
                async {
                    barrier.wait().await;
                    first.reconcile_issue_transfers().await
                },
                async {
                    barrier.wait().await;
                    second.reconcile_issue_transfers().await
                }
            )?;
        } else {
            let (left, right) = tokio::try_join!(
                async {
                    barrier.wait().await;
                    first.transfer_issue(A, &credentials, &issue.id, B, None, key).await
                },
                async {
                    barrier.wait().await;
                    second.transfer_issue(A, &credentials, &issue.id, B, None, key).await
                }
            )?;
            assert_eq!(left, right);
        }
        assert_eq!(first.board_state(B).await?.outstanding_transfer_permits().count(), 0);
        assert_eq!(first.resolve_issue_location(A, &credentials, &issue.id).await?.board, B);
        assert!(
            first
                .read_thread(B, &who, &issue.thread_id)
                .await?
                .transfer_fence
                .is_none()
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_non_author_must_be_admitted_before_the_source_manager_downgrade() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let admin = owner();
    let mut mover = admin.clone();
    mover.access.principal = Principal::Person("mover".to_owned().try_into()?);
    boards(&store, &admin).await?;
    let mut grant = Grant {
        id: "mover-rights".into(),
        grantee: Grantee::Individual(mover.access.principal.clone()),
        pattern: ChannelPattern::Everywhere,
        permissions: [Permission::Read, Permission::Manage, Permission::Post].into(),
    };
    for board in [A, B] {
        store
            .mutate_board(board, &admin, BoardAction::Grant(grant.clone()))
            .await?;
    }
    grant.id = "retained".into();
    grant.permissions = [Permission::Read, Permission::Post].into();
    store.mutate_board(A, &admin, BoardAction::Grant(grant)).await?;
    let issue = store.create_issue(A, &admin, data("manager removal"), None).await?;
    let next = store.create_issue(A, &admin, data("retained read"), None).await?;
    let callers = Credentials(mover, None);
    let barrier = Barrier::new(2);
    let (moved, revoked) = tokio::join!(
        async {
            barrier.wait().await;
            store.transfer_issue(A, &callers, &issue.id, B, None, "race").await
        },
        async {
            barrier.wait().await;
            store
                .mutate_board(
                    A,
                    &admin,
                    BoardAction::Revoke {
                        grant_id: "mover-rights".into(),
                    },
                )
                .await
        }
    );
    let revoked = revoked?.stream_position().as_u64();
    if moved.is_ok() {
        let subject = format!("trogonai.board.v1.events.{A}.board.{A}");
        let stream = js.get_stream("BOARD_EVENTS").await?;
        let mut ordered = false;
        for sequence in 1..revoked {
            let record = stream.get_raw_message(sequence).await?;
            if record.subject.as_str() == subject
                && record
                    .headers
                    .get("Trogon-Event-Type")
                    .is_some_and(|value| value.as_str() == "trogonai.board.board.v1.SourceTransferAdmissionRecorded")
            {
                ordered = true;
            }
        }
        assert!(ordered);
    } else {
        assert!(matches!(
            moved.unwrap_err().downcast_ref::<AccessError>(),
            Some(AccessError::Denied)
        ));
    }
    let rejected = store
        .transfer_issue(A, &callers, &next.id, B, None, "after-downgrade")
        .await
        .unwrap_err();
    assert!(matches!(
        rejected.downcast_ref::<AccessError>(),
        Some(AccessError::Denied)
    ));
    Ok(())
}
