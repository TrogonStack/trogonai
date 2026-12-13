use super::errors::Rejection;
use super::saga::{abandon_destination, key_conflict_rejection, prepare_content};
use super::*;
use board_domain::issue_book::TransferCompletion;

pub(super) async fn reconcile_issue_transfers(root: &Store) -> Result<()> {
    let now = clock_ms()?;
    let boards = root.tenant_board_ids().await?;
    for board in boards {
        if let Err(error) = Box::pin(reconcile_board(root, &board, now)).await {
            tracing::error!(board,%error,"transfer recovery failed for board");
        }
    }
    Ok(())
}

async fn reconcile_board(root: &Store, board: &str, now: u64) -> Result<()> {
    let source = root.for_board(board).await?;
    if let Err(error) = source.reconcile_transfer_permits(board, now).await {
        tracing::error!(board,%error,"transfer permit recovery failed");
    }
    if let Err(error) = source.discover_transfer_processes(board).await {
        tracing::error!(board,%error,"transfer discovery failed");
    }
    let book = source.issue_book(board).await?;
    let locks: Vec<TransferLock> = book.transfers.saga.locks().cloned().collect();
    for lock in locks {
        if let Err(error) = Box::pin(reconcile_lock(root, source, board, &lock, now)).await {
            tracing::error!(board,transfer_id=%lock.id,%error,"transfer lock recovery failed");
        }
    }
    let completions: Vec<TransferCompletion> = book
        .transfers
        .saga
        .completions()
        .map(|(_, completion)| completion.clone())
        .collect();
    for completion in completions {
        if let Err(error) = Box::pin(reconcile_completion(root, source, board, completion)).await {
            tracing::error!(board,%error,"transfer completion recovery failed");
        }
    }
    Ok(())
}

async fn reconcile_completion(root: &Store, source: &Store, board: &str, completion: TransferCompletion) -> Result<()> {
    match completion {
        TransferCompletion::Departed(transfer) => {
            let state = source.transfer_process_state(board, &transfer.id()).await?;
            if state.is_complete() {
                return Ok(());
            }
            if state.lock().is_some() && state.plan().is_none() {
                // Older writers committed departure before retiring content and had no process plan.
                root.retire_transfer_content(
                    board,
                    &transfer.receipt.source.id,
                    transfer.receipt.transfer_id.as_str(),
                    transfer.receipt.revision,
                )
                .await?;
                return Ok(());
            }
            if let (Some(lock), Some(plan)) = (state.lock(), state.plan()) {
                let lock = crate::issues::proto::transfer_lock_from_proto(lock)?;
                let decision = crate::issues::proto::transfer_decision_from_proto(&plan.decision)?;
                if let TransferDecision::Accepted(arrival) = decision {
                    let target = root.for_board(&transfer.receipt.destination.board).await?;
                    Box::pin(root.finish_accepted(source, target, &lock, &arrival)).await?;
                }
            }
        }
        TransferCompletion::Unlocked(rejection) => {
            let state = source.transfer_process_state(board, &rejection.id).await?;
            if !state.is_complete() && state.lock().is_some() {
                root.finish_rejected(source, &rejection).await?;
            }
        }
    }
    Ok(())
}

async fn reconcile_lock(root: &Store, source: &Store, board: &str, lock: &TransferLock, now: u64) -> Result<()> {
    let source_book = source.issue_book(board).await?;
    if source_book.transfers.saga.lock(&lock.id).is_none() {
        return Ok(());
    }
    if let Some(TransferDecision::Rejected(rejection)) = source_book.transfers.saga.decision(&lock.id) {
        let rejection = rejection.clone();
        return root.finish_rejected(source, &rejection).await;
    }
    let target = root.for_board(&lock.identity.destination_board).await?;
    let target_book = target.issue_book(&lock.identity.destination_board).await?;
    match target_book.transfers.saga.decision(&lock.id).cloned() {
        Some(TransferDecision::Accepted(arrival)) => {
            Box::pin(root.finish_accepted(source, target, lock, &arrival)).await
        }
        Some(TransferDecision::Rejected(rejection)) => root.finish_rejected(source, &rejection).await,
        None => {
            let key_claimed_by_other = target_book
                .transfers
                .saga
                .retry(&lock.identity.actor, &lock.identity.key)
                .is_some_and(|retry| retry.id() != &lock.id);
            if key_claimed_by_other {
                let rejection = key_conflict_rejection(lock)?;
                return match abandon_destination(target, &lock.identity.destination_board, lock, &rejection).await? {
                    Some(TransferDecision::Accepted(arrival)) => {
                        Box::pin(root.finish_accepted(source, target, lock, &arrival)).await
                    }
                    Some(TransferDecision::Rejected(rejection)) => root.finish_rejected(source, &rejection).await,
                    None => Ok(()),
                };
            }
            if lock.is_live_at(now) {
                return Ok(());
            }
            let revision = lock
                .issue
                .revision
                .checked_add(1)
                .ok_or(IssueError::Invalid("issue revision overflow"))?;
            let reason = match prepare_content(|| {
                root.prepare_transfer_content(
                    source,
                    board,
                    &lock.identity.destination_board,
                    &lock.issue.id,
                    lock.id.as_str(),
                    revision,
                )
            })
            .await
            {
                Ok(_) => Rejection::Abandoned,
                Err(error)
                    if matches!(
                        error.downcast_ref::<super::content::ContentError>(),
                        Some(super::content::ContentError::Collision)
                    ) =>
                {
                    Rejection::MessageConflict
                }
                Err(_) => return Ok(()),
            };
            let rejection = match reason {
                Rejection::Abandoned => TransferRejection::abandoned(lock.identity.clone(), lock.deadline_ms, now),
                _ => TransferRejection::new(lock.identity.clone(), reason.as_str()),
            }
            .map_err(IssueError::from)?;
            match abandon_destination(target, &lock.identity.destination_board, lock, &rejection).await? {
                Some(TransferDecision::Accepted(arrival)) => {
                    Box::pin(root.finish_accepted(source, target, lock, &arrival)).await
                }
                Some(TransferDecision::Rejected(rejection)) => root.finish_rejected(source, &rejection).await,
                None => Ok(()),
            }
        }
    }
}
