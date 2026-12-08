use super::saga::{Rejection, key_conflict_rejection, prepare_content, retry_content, runtime_event};
use super::*;
use board_domain::issue_book::TransferCompletion;

pub(super) async fn reconcile_issue_transfers(root: &Store) -> Result<()> {
    let now = clock_ms()?;
    let boards = root.tenant_board_ids().await?;
    for board in boards {
        let source = match root.for_board(&board).await {
            Ok(store) => store,
            Err(_) => {
                continue;
            }
        };
        let book = match source.issue_book(&board).await {
            Ok(book) => book,
            Err(_) => {
                continue;
            }
        };
        let locks: Vec<TransferLock> = book.transfers.saga.locks().cloned().collect();
        for lock in locks {
            let _ = reconcile_lock(root, source, &board, &lock, now).await;
        }
        let completions: Vec<TransferCompletion> = book
            .transfers
            .saga
            .completions()
            .map(|(_, completion)| completion.clone())
            .collect();
        for completion in completions {
            match completion {
                TransferCompletion::Departed(transfer) => {
                    let _ = retry_content(|| {
                        root.retire_transfer_content(
                            &board,
                            &transfer.receipt.source.id,
                            transfer.receipt.transfer_id.as_str(),
                            transfer.receipt.revision,
                        )
                    })
                    .await;
                }
                TransferCompletion::Unlocked(rejection) => {
                    let _ = retry_content(|| {
                        root.discard_transfer_content(
                            &rejection.identity.destination_board,
                            &rejection.identity.source.id,
                            rejection.id.as_str(),
                        )
                    })
                    .await;
                }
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
        Some(TransferDecision::Accepted(arrival)) => root.finish_accepted(source, target, lock, &arrival).await,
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
                        root.finish_accepted(source, target, lock, &arrival).await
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
            let rejection = TransferRejection::new(lock.identity.clone(), reason.as_str())
                .map_err(|error| anyhow::Error::new(IssueError::from(error)))?;
            match abandon_destination(target, &lock.identity.destination_board, lock, &rejection).await? {
                Some(TransferDecision::Accepted(arrival)) => root.finish_accepted(source, target, lock, &arrival).await,
                Some(TransferDecision::Rejected(rejection)) => root.finish_rejected(source, &rejection).await,
                None => Ok(()),
            }
        }
    }
}

async fn abandon_destination(
    target: &Store,
    board: &str,
    lock: &TransferLock,
    rejection: &TransferRejection,
) -> Result<Option<TransferDecision>> {
    for _ in 0..10 {
        let head = target.stream.get_info().await?.state.last_sequence;
        let book = target.issue_book(board).await?;
        if let Some(decision) = book.transfers.saga.decision(&lock.id) {
            return Ok(Some(decision.clone()));
        }
        let rejection = if book
            .transfers
            .saga
            .retry(&lock.identity.actor, &lock.identity.key)
            .is_some_and(|retry| retry.id() != &lock.id)
        {
            key_conflict_rejection(lock)?
        } else {
            rejection.clone()
        };
        let command = if rejection.reason == Rejection::KeyConflict.as_str() {
            TransferCommand::RejectKeyConflict(rejection.clone())
        } else {
            TransferCommand::Reject(rejection.clone())
        };
        match book.transfers.saga.decide(command) {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(book.transfers.saga.decision(&lock.id).cloned()),
            Err(TransferSagaError::DecisionConflict | TransferSagaError::KeyConflict) => continue,
            Err(error) => return Err(IssueError::from(error).into()),
        }
        let event = runtime_event(TransferSagaEvent::Rejected(rejection.clone()));
        let ledger = event.ledger_event();
        if target
            .append_board_event_at(
                head,
                format!("trogonai.board.v1.events.{board}.issue.issues"),
                event.kind(),
                &lock.identity.actor,
                EventEncode::encode(&ledger)?,
            )
            .await?
        {
            return Ok(Some(TransferDecision::Rejected(rejection)));
        }
    }
    Ok(None)
}
