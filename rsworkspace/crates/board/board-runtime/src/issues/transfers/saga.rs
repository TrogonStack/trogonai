use super::arrival::{AcceptArrival, ArrivalError};
use super::driver::Effects;
use super::errors::Rejection;
use super::thread_fence::FenceAction;
use super::*;
use board_domain::board::source_admission::Outcome;
use trogonai_proto::issues::v1::TransferStep;

use super::constants::TRANSFER_LOCK_TIMEOUT_MS;

pub(super) fn rejection_error(rejection: &TransferRejection) -> anyhow::Error {
    match rejection.reason.as_str() {
        "enrolled" => TransferError::Enrolled.into(),
        "message_conflict" => TransferError::MessageConflict.into(),
        "issue_collision" => IssueError::Invalid("destination issue identifier collision").into(),
        "thread_collision" => IssueError::Invalid("destination thread identifier collision").into(),
        "unreadable" => IssueError::Missing.into(),
        "access_denied" => AccessError::Denied.into(),
        "invalid" => IssueError::Invalid("destination issue is not valid for this board").into(),
        "workflow_mapping_required" => IssueError::Invalid("transfer workflow mapping").into(),
        "key_conflict" => IssueError::KeyConflict.into(),
        other => TransferError::Rejected(other.to_owned()).into(),
    }
}

pub(super) fn lock_for_input<'a>(book: &'a Book, input: &str) -> Option<&'a TransferLock> {
    if let Ok(number) = input.trim_start_matches('#').parse::<u64>() {
        let id = book.numbers.get(&number)?;
        book.transfers.saga.lock_for_issue(id)
    } else {
        book.transfers.saga.lock_for_issue(input)
    }
}

fn saga_error(error: TransferSagaError) -> anyhow::Error {
    IssueError::from(error).into()
}

fn request_matches(
    transfer: &Transfer,
    input: &str,
    destination: &str,
    expected: Option<u64>,
    destination_step_id: Option<&str>,
) -> bool {
    let identity = &transfer.identity();
    let source = &identity.source;
    let input_matches = input == source.id || input.trim_start_matches('#').parse::<u64>().ok() == Some(source.number);
    input_matches
        && identity.destination_board == destination
        && identity.expected == expected
        && transfer.destination_step_id.as_deref() == destination_step_id
}

fn identity_matches(identity: &TransferIdentity, input: &str, destination: &str, expected: Option<u64>) -> bool {
    let source = &identity.source;
    let input_matches = input == source.id || input.trim_start_matches('#').parse::<u64>().ok() == Some(source.number);
    input_matches && identity.destination_board == destination && identity.expected == expected
}

fn retry_source_board(retry: &TransferRetry) -> &str {
    match retry {
        TransferRetry::Pending(lock) => &lock.identity.source.board,
        TransferRetry::Accepted(transfer) | TransferRetry::Departed(transfer) => &transfer.receipt.source.board,
        TransferRetry::Rejected(rejection) | TransferRetry::Unlocked(rejection) => &rejection.identity.source.board,
    }
}

fn is_key_conflict(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<IssueError>(), Some(IssueError::KeyConflict))
}

pub(super) fn key_conflict_rejection(lock: &TransferLock) -> Result<TransferRejection> {
    TransferRejection::new(lock.identity.clone(), Rejection::KeyConflict.as_str()).map_err(saga_error)
}

fn decision_matches(decision: &TransferDecision, lock: &TransferLock) -> bool {
    match decision {
        TransferDecision::Accepted(arrival) => {
            arrival.id() == lock.id
                && arrival.transfer.identity() == lock.identity
                && Transfer::from_lock(lock, arrival.transfer.receipt.clone())
                    .is_ok_and(|transfer| transfer == arrival.transfer)
        }
        TransferDecision::Rejected(rejection) => rejection.id == lock.id && rejection.identity == lock.identity,
    }
}

async fn append_source_command(source: &Store, board: &str, actor: &str, command: TransferCommand) -> Result<bool> {
    for _ in 0..10 {
        let (_, position) = source.issue_book_at(board).await?;
        match Box::pin(super::ledger::commit_transfer_at(
            source,
            board,
            actor,
            command.clone(),
            position,
        ))
        .await?
        {
            Some(true) => return Ok(true),
            None => return Ok(false),
            Some(false) => continue,
        }
    }
    Err(IssueError::RevisionConflict.into())
}

async fn append_destination_decision(
    destination: &Store,
    board: &str,
    actor: &str,
    command: TransferCommand,
    head: u64,
) -> Result<bool> {
    Ok(Box::pin(super::ledger::commit_transfer_at(
        destination,
        board,
        actor,
        command,
        head,
    ))
    .await?
    .unwrap_or(false))
}

async fn append_rejection_for_lock(
    destination: &Store,
    board: &str,
    lock: &TransferLock,
    head: u64,
    rejection: TransferRejection,
) -> Result<Option<TransferRejection>> {
    let rejection = if rejection.reason == Rejection::KeyConflict.as_str() {
        rejection
    } else {
        match Box::pin(append_destination_decision(
            destination,
            board,
            &lock.identity.actor,
            TransferCommand::Reject(rejection.clone()),
            head,
        ))
        .await
        {
            Ok(true) => return Ok(Some(rejection)),
            Ok(false) => return Ok(None),
            Err(error) if is_key_conflict(&error) => key_conflict_rejection(lock)?,
            Err(error) => return Err(error),
        }
    };
    if Box::pin(append_destination_decision(
        destination,
        board,
        &lock.identity.actor,
        TransferCommand::RejectKeyConflict(rejection.clone()),
        head,
    ))
    .await?
    {
        Ok(Some(rejection))
    } else {
        Ok(None)
    }
}

async fn ensure_destination_channel(target: &Store, board: &str, channel: &ChannelPath, actor: &str) -> Result<()> {
    target.record_channel(board, channel.clone(), actor).await
}

pub(super) async fn retry_content<F, Fut>(mut operation: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let mut last = None;
    for _ in 0..64 {
        match operation().await {
            Ok(()) => return Ok(()),
            Err(error) if retryable_content_error(&error) => {
                last = Some(error);
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| super::content::ContentError::Busy.into()))
}

fn retryable_content_error(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<super::content::ContentError>(),
        Some(
            super::content::ContentError::Busy
                | super::content::ContentError::Stale
                | super::content::ContentError::Collision
        )
    )
}

pub(super) async fn prepare_content<F, Fut>(mut operation: F) -> Result<super::content::PreparedTransferContent>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<super::content::PreparedTransferContent>>,
{
    let mut last = None;
    for _ in 0..16 {
        match operation().await {
            Ok(prepared) => return Ok(prepared),
            Err(error) if retryable_content_error(&error) => {
                last = Some(error);
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| super::content::ContentError::Busy.into()))
}

enum DestinationPlan {
    Accept,
    Reject(Rejection),
}

impl Store {
    pub(super) async fn apply_transfer(
        &self,
        callers: &impl BoardCallers,
        request: TransferRequest<'_>,
    ) -> Result<TransferReceipt> {
        let TransferRequest {
            board,
            input,
            destination,
            expected,
            key,
            destination_step_id,
        } = request;
        crate::board_id(board)?;
        crate::board_id(destination)?;
        ensure!(
            board != destination && !key.trim().is_empty() && key.len() <= 512,
            IssueError::Invalid("issue transfer destination or key")
        );
        let source = self.for_board(board).await?;
        let target = self.for_board(destination).await?;
        let from = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        let to = callers.caller(destination).await?.ok_or(AccessError::Denied)?;
        ensure!(
            from.access.principal == to.access.principal && from.actor() == to.actor(),
            AccessError::Denied
        );
        let actor = from.actor();
        let source_book = source.issue_book(board).await?;
        if let Some(retry) = source_book.transfers.saga.retry(&actor, key) {
            return Box::pin(self.resume_request(source, target, callers, &request, retry)).await;
        }
        if let Some(transfer) = source_book
            .transfers
            .receipts
            .get(&actor)
            .and_then(|receipts| receipts.get(key))
        {
            ensure!(
                request_matches(transfer, input, destination, expected, destination_step_id),
                IssueError::KeyConflict
            );
            Box::pin(self.ensure_transfer_readable(source, target, callers, transfer)).await?;
            return Ok(transfer.receipt.clone());
        }
        let target_book = target.issue_book(destination).await?;
        if let Some(retry) = target_book.transfers.saga.retry(&actor, key) {
            ensure!(retry_source_board(&retry) == board, IssueError::KeyConflict);
        }

        let mut committed = None;
        for _ in 0..10 {
            let (book, head) = source.issue_book_at(board).await?;
            if let Some(retry) = book.transfers.saga.retry(&actor, key) {
                return Box::pin(self.resume_request(source, target, callers, &request, retry)).await;
            }
            let source_board = Box::pin(source.board_state(board)).await?;
            let target_board = Box::pin(target.board_state(destination)).await?;
            let issue = book.get(input)?;
            ensure!(
                can_read(&source_board, &from.access, &issue.data.channel),
                IssueError::Missing
            );
            for (rights, who) in [(&source_board, &from), (&target_board, &to)] {
                let permissions = rights.resolve(&who.access, &issue.data.channel).permissions;
                ensure!(
                    permissions.contains(&Permission::Read)
                        && (permissions.contains(&Permission::Manage) || permissions.contains(&Permission::Post)),
                    AccessError::Denied
                );
            }
            ensure!(can_edit(&source_board, &from, issue), AccessError::Denied);
            ensure!(issue.is_open(), TransferError::Closed);
            ensure!(
                !book.work.values().any(|links| links.contains_key(&issue.id)),
                TransferError::LinkedWork
            );
            let discussion = source.thread_state(board, &issue.thread_id).await?;
            ensure!(discussion.task().is_none(), TransferError::Enrolled);
            ensure!(
                !discussion.conversation().locked
                    || source_board
                        .resolve(&from.access, &issue.data.channel)
                        .permissions
                        .contains(&Permission::Manage),
                AccessError::Denied
            );
            ensure!(
                expected.is_none_or(|revision| revision == issue.revision),
                IssueError::RevisionConflict
            );
            let identity = TransferIdentity::new(
                IssueLocation {
                    board: board.into(),
                    id: issue.id.clone(),
                    number: issue.number,
                },
                destination,
                actor.clone(),
                request.key,
                expected,
            )
            .map_err(saga_error)?;
            let home = self
                .routed_binding(board, &issue.id)
                .await?
                .or_else(|| book.accepted_transfer(&issue.id))
                .map_or_else(
                    || (board.to_owned(), issue.number),
                    |transfer| (transfer.home, transfer.home_number),
                );
            let explicit_step = destination_step_id
                .map(board_domain::workflow_step::WorkflowStepId::parse)
                .transpose()
                .map_err(|_| IssueError::Invalid("transfer destination step"))?;
            let base = board_domain::workflow_step::WorkflowBaseStatus::from_issue_status(&issue.data.status);
            target_book
                .workflow
                .resolve_transfer_step(issue.workflow_step_id.as_ref(), base, explicit_step.as_ref())
                .map_err(|_| IssueError::Invalid("transfer workflow mapping"))?;
            let lock = TransferLock::new(
                identity,
                issue.clone(),
                home.0,
                home.1,
                clock_ms()?.saturating_add(TRANSFER_LOCK_TIMEOUT_MS),
            )
            .map_err(saga_error)?
            .with_destination_step(destination_step_id.map(str::to_owned))
            .map_err(saga_error)?;
            if Box::pin(super::ledger::commit_transfer_at(
                source,
                board,
                &actor,
                TransferCommand::Lock(lock.clone()),
                head,
            ))
            .await?
            .unwrap_or(false)
            {
                committed = Some(lock);
                break;
            }
        }
        let lock = committed.ok_or(IssueError::RevisionConflict)?;
        #[cfg(feature = "test-support")]
        super::test_hook::checkpoint(super::test_hook::CrashAfter::SourceLock)?;
        Box::pin(source.start_transfer_process(&lock)).await?;
        Box::pin(self.resume_request(source, target, callers, &request, TransferRetry::Pending(lock))).await
    }

    async fn resume_request(
        &self,
        source: &Store,
        target: &Store,
        callers: &impl BoardCallers,
        request: &TransferRequest<'_>,
        retry: TransferRetry,
    ) -> Result<TransferReceipt> {
        let board = request.board;
        let destination = request.destination;
        match retry {
            TransferRetry::Pending(lock) => {
                ensure!(
                    identity_matches(&lock.identity, request.input, destination, request.expected)
                        && lock.destination_step_id.as_deref() == request.destination_step_id,
                    IssueError::KeyConflict
                );
                Box::pin(self.resume_lock(source, target, callers, &lock)).await
            }
            TransferRetry::Accepted(transfer) => {
                ensure!(
                    request_matches(
                        &transfer,
                        request.input,
                        destination,
                        request.expected,
                        request.destination_step_id
                    ),
                    IssueError::KeyConflict
                );
                Box::pin(self.ensure_transfer_readable(source, target, callers, &transfer)).await?;
                let book = source.issue_book(board).await?;
                match book.transfers.saga.lock(&transfer.id()).cloned() {
                    Some(lock) => Box::pin(self.resume_lock(source, target, callers, &lock)).await,
                    None => match book.transfers.saga.retry(&transfer.actor, &transfer.key) {
                        Some(TransferRetry::Departed(transfer)) => Ok(transfer.receipt),
                        Some(TransferRetry::Rejected(rejection) | TransferRetry::Unlocked(rejection)) => {
                            Err(rejection_error(&rejection))
                        }
                        _ => Err(IssueError::RevisionConflict.into()),
                    },
                }
            }
            TransferRetry::Departed(transfer) => {
                ensure!(
                    request_matches(
                        &transfer,
                        request.input,
                        destination,
                        request.expected,
                        request.destination_step_id
                    ),
                    IssueError::KeyConflict
                );
                self.ensure_transfer_readable(source, target, callers, &transfer)
                    .await?;
                Box::pin(retry_content(|| {
                    self.retire_transfer_content(
                        board,
                        &transfer.receipt.source.id,
                        transfer.receipt.transfer_id.as_str(),
                        transfer.receipt.revision,
                    )
                }))
                .await?;
                Ok(transfer.receipt)
            }
            TransferRetry::Rejected(rejection) => {
                ensure!(
                    identity_matches(&rejection.identity, request.input, destination, request.expected),
                    IssueError::KeyConflict
                );
                Box::pin(self.finish_rejected(source, &rejection)).await?;
                Err(rejection_error(&rejection))
            }
            TransferRetry::Unlocked(rejection) => {
                ensure!(
                    identity_matches(&rejection.identity, request.input, destination, request.expected),
                    IssueError::KeyConflict
                );
                Box::pin(retry_content(|| {
                    self.discard_transfer_content(
                        &rejection.identity.destination_board,
                        &rejection.identity.source.id,
                        rejection.id.as_str(),
                    )
                }))
                .await?;
                Err(rejection_error(&rejection))
            }
        }
    }

    async fn resume_lock(
        &self,
        source: &Store,
        target: &Store,
        callers: &impl BoardCallers,
        lock: &TransferLock,
    ) -> Result<TransferReceipt> {
        let board = lock.identity.source.board.as_str();
        let source_book = source.issue_book(board).await?;
        let Some(current) = source_book.transfers.saga.lock(&lock.id) else {
            let actor = &lock.identity.actor;
            let key = &lock.identity.key;
            return match source_book.transfers.saga.retry(actor, key) {
                Some(TransferRetry::Departed(transfer)) => {
                    Box::pin(retry_content(|| {
                        self.retire_transfer_content(
                            board,
                            &transfer.receipt.source.id,
                            transfer.receipt.transfer_id.as_str(),
                            transfer.receipt.revision,
                        )
                    }))
                    .await?;
                    Ok(transfer.receipt)
                }
                Some(TransferRetry::Rejected(rejection)) => {
                    Box::pin(self.finish_rejected(source, &rejection)).await?;
                    Err(rejection_error(&rejection))
                }
                Some(TransferRetry::Unlocked(rejection)) => {
                    Box::pin(retry_content(|| {
                        self.discard_transfer_content(
                            &rejection.identity.destination_board,
                            &rejection.identity.source.id,
                            rejection.id.as_str(),
                        )
                    }))
                    .await?;
                    Err(rejection_error(&rejection))
                }
                _ => Err(IssueError::RevisionConflict.into()),
            };
        };
        Box::pin(source.start_transfer_process(current)).await?;
        if let Some(TransferDecision::Rejected(rejection)) = source_book.transfers.saga.decision(&current.id) {
            let rejection = rejection.clone();
            Box::pin(self.finish_rejected(source, &rejection)).await?;
            return Err(rejection_error(&rejection));
        }
        let caller = callers.caller(board).await?.ok_or(AccessError::Denied)?;
        let admission = Box::pin(source.admit_source_transfer(current, &caller)).await?;
        let eligibility = match admission {
            Outcome::Allowed | Outcome::AllowedAsManager => {
                Box::pin(source.transfer_thread_fence(
                    board,
                    &current.issue.id,
                    &current.id,
                    FenceAction::Acquire {
                        manager: admission == Outcome::AllowedAsManager,
                    },
                ))
                .await
            }
            Outcome::Denied => Err(AccessError::Denied.into()),
            Outcome::Unreadable => Err(IssueError::Missing.into()),
            Outcome::Unspecified => return Err(IssueError::Invalid("source admission outcome").into()),
        };
        if let Err(error) = eligibility {
            if matches!(error.downcast_ref::<ThreadError>(), Some(ThreadError::TransferFenced))
                && source
                    .issue_book(board)
                    .await?
                    .transfers
                    .saga
                    .lock(&current.id)
                    .is_none()
            {
                return Box::pin(self.resume_lock(source, target, callers, current)).await;
            }
            let reason = match error.downcast_ref::<ThreadError>() {
                Some(ThreadError::Enrolled) => Rejection::Enrolled,
                Some(ThreadError::Locked) => Rejection::AccessDenied,
                _ if matches!(error.downcast_ref::<AccessError>(), Some(AccessError::Denied)) => {
                    Rejection::AccessDenied
                }
                _ if matches!(error.downcast_ref::<IssueError>(), Some(IssueError::Missing)) => Rejection::Unreadable,
                _ => return Err(error),
            };
            let rejection = TransferRejection::new(current.identity.clone(), reason.as_str()).map_err(saga_error)?;
            match Box::pin(abandon_destination(
                target,
                &current.identity.destination_board,
                current,
                &rejection,
            ))
            .await?
            {
                Some(TransferDecision::Rejected(rejection)) => {
                    Box::pin(self.finish_rejected(source, &rejection)).await?;
                    return Err(rejection_error(&rejection));
                }
                Some(TransferDecision::Accepted(arrival)) => {
                    Box::pin(self.finish_accepted(source, target, current, &arrival)).await?;
                    return Ok(arrival.transfer.receipt);
                }
                None => return Err(IssueError::RevisionConflict.into()),
            }
        }
        #[cfg(feature = "test-support")]
        super::test_hook::checkpoint(super::test_hook::CrashAfter::ThreadFence)?;
        Box::pin(source.record_thread_fenced(current, admission == Outcome::AllowedAsManager)).await?;
        Box::pin(self.fence_transfer_content(board, &current.issue.id, current.id.as_str())).await?;
        let decision = Box::pin(self.ensure_destination_decision(source, target, callers, current)).await?;
        #[cfg(feature = "test-support")]
        super::test_hook::checkpoint(super::test_hook::CrashAfter::DestinationDecision)?;
        Box::pin(target.release_decided_permit(&current.identity.destination_board, &super::permit::evidence(current)))
            .await?;
        match decision {
            TransferDecision::Accepted(arrival) => {
                Box::pin(self.finish_accepted(source, target, current, &arrival)).await?;
                Ok(arrival.transfer.receipt)
            }
            TransferDecision::Rejected(rejection) => {
                Box::pin(self.finish_rejected(source, &rejection)).await?;
                Err(rejection_error(&rejection))
            }
        }
    }

    async fn ensure_transfer_readable(
        &self,
        source: &Store,
        target: &Store,
        callers: &impl BoardCallers,
        transfer: &Transfer,
    ) -> Result<()> {
        let board = transfer.receipt.source.board.as_str();
        let destination = transfer.receipt.destination.board.as_str();
        let who = callers.caller(board).await?.ok_or(IssueError::Missing)?;
        let to = callers.caller(destination).await?.ok_or(IssueError::Missing)?;
        ensure!(
            can_read(
                &Box::pin(source.board_state(board)).await?,
                &who.access,
                &transfer.channel
            ) && can_read(
                &Box::pin(target.board_state(destination)).await?,
                &to.access,
                &transfer.channel
            ),
            IssueError::Missing
        );
        Ok(())
    }

    async fn ensure_destination_decision(
        &self,
        source: &Store,
        target: &Store,
        callers: &impl BoardCallers,
        lock: &TransferLock,
    ) -> Result<TransferDecision> {
        let board = lock.identity.source.board.as_str();
        let destination = &lock.identity.destination_board;
        for _ in 0..10 {
            let (target_book, ledger_position) = target.issue_book_at(destination).await?;
            if let Some(decision) = target_book.transfers.saga.decision(&lock.id) {
                ensure!(
                    decision_matches(decision, lock),
                    IssueError::Invalid("transfer decision")
                );
                return Ok(decision.clone());
            }
            if let Some(retry) = target_book
                .transfers
                .saga
                .retry(&lock.identity.actor, &lock.identity.key)
                && retry.id() != &lock.id
            {
                let rejection = key_conflict_rejection(lock)?;
                if let Some(rejection) = Box::pin(append_rejection_for_lock(
                    target,
                    destination,
                    lock,
                    ledger_position,
                    rejection,
                ))
                .await?
                {
                    return Ok(TransferDecision::Rejected(rejection));
                }
                continue;
            }
            let revision = lock
                .issue
                .revision
                .checked_add(1)
                .ok_or(IssueError::Invalid("issue revision overflow"))?;
            let prepared = match Box::pin(prepare_content(|| {
                self.prepare_transfer_content(source, board, destination, &lock.issue.id, lock.id.as_str(), revision)
            }))
            .await
            {
                Ok(prepared) => prepared,
                Err(error) => {
                    if matches!(
                        error.downcast_ref::<super::content::ContentError>(),
                        Some(super::content::ContentError::Collision)
                    ) {
                        let rejection =
                            TransferRejection::new(lock.identity.clone(), Rejection::MessageConflict.as_str())
                                .map_err(saga_error)?;
                        if let Some(rejection) = Box::pin(append_rejection_for_lock(
                            target,
                            destination,
                            lock,
                            ledger_position,
                            rejection,
                        ))
                        .await?
                        {
                            return Ok(TransferDecision::Rejected(rejection));
                        }
                        continue;
                    }
                    if matches!(
                        error.downcast_ref::<super::content::ContentError>(),
                        Some(super::content::ContentError::Busy | super::content::ContentError::Stale)
                    ) {
                        continue;
                    }
                    return Err(error);
                }
            };
            ensure!(
                prepared.transfer_id == lock.id.as_str() && prepared.issue_id == lock.issue.id,
                IssueError::Invalid("transfer content identity")
            );
            let _ = (
                prepared.thread_events,
                prepared.artifact_events,
                prepared.form_uploads,
                prepared.attachment_blobs,
            );
            let source_book = source.issue_book(board).await?;
            if source_book.transfers.saga.lock(&lock.id).is_none() {
                continue;
            }
            let plan = match Box::pin(self.plan_destination(source, target, callers, &target_book, lock)).await {
                Ok(plan) => plan,
                Err(error) => {
                    if target
                        .issue_book(destination)
                        .await?
                        .transfers
                        .saga
                        .decision(&lock.id)
                        .is_some()
                    {
                        continue;
                    }
                    return Err(error);
                }
            };
            match plan {
                DestinationPlan::Accept => {
                    Box::pin(ensure_destination_channel(
                        target,
                        destination,
                        &lock.issue.data.channel,
                        &lock.identity.actor,
                    ))
                    .await?;
                    let command = AcceptArrival {
                        lock,
                        source: &source_book,
                        at: clock_ms()?,
                    };
                    match Box::pin(target.commit_at(destination, &command, &lock.identity.actor, ledger_position)).await
                    {
                        Ok(false) => continue,
                        Err(error)
                            if error.chain().any(|cause| {
                                matches!(cause.downcast_ref::<ArrivalError>(), Some(ArrivalError::AlreadyDecided))
                            }) => {}
                        Err(error) => return Err(error),
                        Ok(true) => {}
                    }
                    let book = target.issue_book(destination).await?;
                    let decision = book
                        .transfers
                        .saga
                        .decision(&lock.id)
                        .context("arrival decision missing after append")?;
                    ensure!(
                        decision_matches(decision, lock),
                        IssueError::Invalid("transfer decision")
                    );
                    return Ok(decision.clone());
                }
                DestinationPlan::Reject(reason) => {
                    let rejection =
                        TransferRejection::new(lock.identity.clone(), reason.as_str()).map_err(saga_error)?;
                    if let Some(rejection) =
                        append_rejection_for_lock(target, destination, lock, ledger_position, rejection).await?
                    {
                        return Ok(TransferDecision::Rejected(rejection));
                    }
                }
            }
        }
        Err(IssueError::RevisionConflict.into())
    }

    async fn plan_destination(
        &self,
        source: &Store,
        target: &Store,
        callers: &impl BoardCallers,
        target_book: &Book,
        lock: &TransferLock,
    ) -> Result<DestinationPlan> {
        let destination = &lock.identity.destination_board;
        let caller = callers.caller(destination).await?.ok_or(AccessError::Denied)?;
        ensure!(caller.actor() == lock.identity.actor, AccessError::Denied);
        let target_board = Box::pin(target.board_state(destination)).await?;
        let permissions = target_board
            .resolve(&caller.access, &lock.issue.data.channel)
            .permissions;
        if !permissions.contains(&Permission::Read)
            || !(permissions.contains(&Permission::Manage) || permissions.contains(&Permission::Post))
        {
            return Ok(DestinationPlan::Reject(Rejection::AccessDenied));
        }
        if let Err(error) = Box::pin(target.acquire_transfer_permit(lock, &caller.access)).await {
            if matches!(
                error.downcast_ref::<board_domain::board::transfer_permits::PermitError>(),
                Some(board_domain::board::transfer_permits::PermitError::Denied)
            ) {
                return Ok(DestinationPlan::Reject(Rejection::AccessDenied));
            }
            return Err(error);
        }
        #[cfg(feature = "test-support")]
        super::test_hook::checkpoint(super::test_hook::CrashAfter::Permit)?;
        if target_book.issues.contains_key(&lock.issue.id) {
            return Ok(DestinationPlan::Reject(Rejection::IssueCollision));
        }
        if target
            .thread_state(destination, &lock.issue.thread_id)
            .await?
            .channel
            .is_some()
        {
            return Ok(DestinationPlan::Reject(Rejection::ThreadCollision));
        }
        if let Some(reason) = Box::pin(source.acquire_transfer_claims(target, lock)).await? {
            return Ok(DestinationPlan::Reject(reason));
        }
        Ok(DestinationPlan::Accept)
    }

    pub(super) async fn finish_accepted(
        &self,
        source: &Store,
        target: &Store,
        lock: &TransferLock,
        arrival: &TransferArrival,
    ) -> Result<()> {
        let board = lock.identity.source.board.as_str();
        let transfer = &arrival.transfer;
        let revision = lock
            .issue
            .revision
            .checked_add(1)
            .ok_or(IssueError::Invalid("issue revision overflow"))?;
        ensure!(
            transfer.receipt.revision == revision && arrival.issue.revision == revision,
            IssueError::Invalid("transfer decision")
        );
        let effects = Box::pin(Effects::begin(source, &TransferDecision::Accepted(arrival.clone()))).await?;
        if !Box::pin(effects.done(source, TransferStep::ContentActivated)).await? {
            Box::pin(source.finalize_transfer_claims(target, lock)).await?;
            let activate = Box::pin(retry_content(|| {
                self.activate_transfer_content(
                    &transfer.receipt.destination.board,
                    &transfer.receipt.destination.id,
                    transfer.receipt.transfer_id.as_str(),
                    transfer.receipt.revision,
                )
            }))
            .await;
            if let Err(error) = activate {
                if !matches!(
                    error.downcast_ref::<super::content::ContentError>(),
                    Some(super::content::ContentError::NotPrepared)
                ) {
                    return Err(error);
                }
                Box::pin(prepare_content(|| {
                    self.prepare_transfer_content(
                        source,
                        board,
                        &transfer.receipt.destination.board,
                        &transfer.receipt.destination.id,
                        transfer.receipt.transfer_id.as_str(),
                        transfer.receipt.revision,
                    )
                }))
                .await?;
                Box::pin(retry_content(|| {
                    self.activate_transfer_content(
                        &transfer.receipt.destination.board,
                        &transfer.receipt.destination.id,
                        transfer.receipt.transfer_id.as_str(),
                        transfer.receipt.revision,
                    )
                }))
                .await?;
            }
            Box::pin(effects.confirm_step(source, TransferStep::ContentActivated)).await?;
        }
        if !Box::pin(effects.done(source, TransferStep::HomeRecorded)).await? {
            Box::pin(self.record_transfer_ownership(source, target, transfer, &effects)).await?;
        }
        if !Box::pin(effects.done(source, TransferStep::RelationshipsRelocated)).await? {
            Box::pin(self.relocate_relationships(source, target, transfer)).await?;
            Box::pin(effects.confirm_step(source, TransferStep::RelationshipsRelocated)).await?;
        }
        if !Box::pin(effects.done(source, TransferStep::SourceDeparted)).await? {
            Box::pin(append_source_command(
                source,
                board,
                &lock.identity.actor,
                TransferCommand::Depart(transfer.clone()),
            ))
            .await?;
            Box::pin(effects.confirm_step(source, TransferStep::SourceDeparted)).await?;
        }
        if !Box::pin(effects.done(source, TransferStep::SourceRetired)).await? {
            Box::pin(source.transfer_thread_fence(board, &lock.issue.id, &lock.id, FenceAction::Release)).await?;
            Box::pin(retry_content(|| {
                self.retire_transfer_content(
                    board,
                    &transfer.receipt.source.id,
                    transfer.receipt.transfer_id.as_str(),
                    transfer.receipt.revision,
                )
            }))
            .await?;
            Box::pin(effects.confirm_step(source, TransferStep::SourceRetired)).await?;
        }
        Box::pin(effects.finish(source)).await
    }

    pub(super) async fn finish_rejected(&self, source: &Store, rejection: &TransferRejection) -> Result<()> {
        let board = rejection.identity.source.board.as_str();
        let destination = self.for_board(&rejection.identity.destination_board).await?;
        let effects = Box::pin(Effects::begin(source, &TransferDecision::Rejected(rejection.clone()))).await?;
        Box::pin(source.cancel_transfer_claims(destination, rejection)).await?;
        Box::pin(append_source_command(
            source,
            board,
            &rejection.identity.actor,
            TransferCommand::Reject(rejection.clone()),
        ))
        .await?;
        #[cfg(feature = "test-support")]
        super::test_hook::checkpoint(super::test_hook::CrashAfter::SourceRejected)?;
        Box::pin(effects.confirm_step(source, TransferStep::SourceRejected)).await?;
        Box::pin(append_source_command(
            source,
            board,
            &rejection.identity.actor,
            TransferCommand::Unlock(rejection.clone()),
        ))
        .await?;
        Box::pin(effects.confirm_step(source, TransferStep::SourceUnlocked)).await?;
        Box::pin(source.transfer_thread_fence(
            board,
            &rejection.identity.source.id,
            &rejection.id,
            FenceAction::Release,
        ))
        .await?;
        Box::pin(retry_content(|| {
            self.discard_transfer_content(
                &rejection.identity.destination_board,
                &rejection.identity.source.id,
                rejection.id.as_str(),
            )
        }))
        .await?;
        Box::pin(effects.confirm_step(source, TransferStep::ContentDiscarded)).await?;
        Box::pin(effects.finish(source)).await
    }

    async fn relocate_relationships(&self, source: &Store, target: &Store, transfer: &Transfer) -> Result<()> {
        Box::pin(super::relationships::relocate(source, target, transfer)).await
    }
}

pub(super) async fn abandon_destination(
    target: &Store,
    board: &str,
    lock: &TransferLock,
    rejection: &TransferRejection,
) -> Result<Option<TransferDecision>> {
    for _ in 0..10 {
        let (book, head) = target.issue_book_at(board).await?;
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
        if rejection.reason == Rejection::Abandoned.as_str() && lock.is_live_at(clock_ms()?) {
            return Ok(None);
        }
        if Box::pin(super::ledger::commit_transfer_at(
            target,
            board,
            &lock.identity.actor,
            command,
            head,
        ))
        .await?
        .unwrap_or(false)
        {
            return Ok(Some(TransferDecision::Rejected(rejection)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod future_size_tests {
    use super::*;
    use std::future::Future;

    struct Callers;

    impl BoardCallers for Callers {
        async fn caller(&self, _: &str) -> Result<Option<crate::caller::Caller>> {
            Ok(None)
        }
    }

    fn apply_transfer_size<'a, F: Future + 'a>(
        _: impl FnOnce(&'a Store, &'a Callers, TransferRequest<'a>) -> F,
    ) -> usize {
        std::mem::size_of::<F>()
    }

    fn resume_lock_size<'a, F: Future + 'a>(
        _: impl FnOnce(&'a Store, &'a Store, &'a Store, &'a Callers, &'a TransferLock) -> F,
    ) -> usize {
        std::mem::size_of::<F>()
    }

    fn ensure_decision_size<'a, F: Future + 'a>(
        _: impl FnOnce(&'a Store, &'a Store, &'a Store, &'a Callers, &'a TransferLock) -> F,
    ) -> usize {
        std::mem::size_of::<F>()
    }

    fn finish_accepted_size<'a, F: Future + 'a>(
        _: impl FnOnce(&'a Store, &'a Store, &'a Store, &'a TransferLock, &'a TransferArrival) -> F,
    ) -> usize {
        std::mem::size_of::<F>()
    }

    fn finish_rejected_size<'a, F: Future + 'a>(
        _: impl FnOnce(&'a Store, &'a Store, &'a TransferRejection) -> F,
    ) -> usize {
        std::mem::size_of::<F>()
    }

    #[test]
    fn transfer_futures_stay_below_the_large_future_threshold() {
        const LIMIT: usize = 12 * 1024;
        let sizes = [
            (
                "apply_transfer",
                apply_transfer_size(|store, callers, request| store.apply_transfer(callers, request)),
            ),
            (
                "resume_lock",
                resume_lock_size(|store, source, target, callers, lock| {
                    store.resume_lock(source, target, callers, lock)
                }),
            ),
            (
                "ensure_destination_decision",
                ensure_decision_size(|store, source, target, callers, lock| {
                    store.ensure_destination_decision(source, target, callers, lock)
                }),
            ),
            (
                "finish_accepted",
                finish_accepted_size(|store, source, target, lock, arrival| {
                    store.finish_accepted(source, target, lock, arrival)
                }),
            ),
            (
                "finish_rejected",
                finish_rejected_size(|store, source, rejection| store.finish_rejected(source, rejection)),
            ),
        ];
        for (name, bytes) in sizes {
            assert!(bytes < LIMIT, "{name} future is {bytes} bytes");
        }
    }
}
