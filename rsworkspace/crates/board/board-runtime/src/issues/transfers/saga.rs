use super::*;
use board_domain::board::BoardAction;
use board_domain::thread::ThreadEvent;
use futures_util::StreamExt;
use trogon_decider::{EventData, EventDecode};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_decider_runtime::EventDecodeOutcome;

use super::constants::TRANSFER_LOCK_TIMEOUT_MS;

#[derive(Clone, Copy)]
struct TransferRequest<'a> {
    board: &'a str,
    destination: &'a str,
    input: &'a str,
    expected: Option<u64>,
    key: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rejection {
    MessageConflict,
    IssueCollision,
    ThreadCollision,
    AccessDenied,
    Invalid,
    Abandoned,
    KeyConflict,
}

impl Rejection {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::MessageConflict => "message_conflict",
            Self::IssueCollision => "issue_collision",
            Self::ThreadCollision => "thread_collision",
            Self::AccessDenied => "access_denied",
            Self::Invalid => "invalid",
            Self::Abandoned => "abandoned",
            Self::KeyConflict => "key_conflict",
        }
    }
}

pub(super) fn rejection_error(rejection: &TransferRejection) -> anyhow::Error {
    match rejection.reason.as_str() {
        "message_conflict" => TransferError::MessageConflict.into(),
        "issue_collision" => IssueError::Invalid("destination issue identifier collision").into(),
        "thread_collision" => IssueError::Invalid("destination thread identifier collision").into(),
        "access_denied" => AccessError::Denied.into(),
        "invalid" => IssueError::Invalid("destination issue is not valid for this board").into(),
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

pub(super) fn runtime_event(event: TransferSagaEvent) -> TransferEvent {
    match event {
        TransferSagaEvent::Locked(lock) => TransferEvent::Locked(lock),
        TransferSagaEvent::Arrived(arrival) => TransferEvent::Arrived {
            transfer: arrival.transfer,
            issue: arrival.issue,
        },
        TransferSagaEvent::Rejected(rejection) => TransferEvent::Rejected(rejection),
        TransferSagaEvent::Departed(transfer) => TransferEvent::Departed(transfer),
        TransferSagaEvent::Unlocked(rejection) => TransferEvent::Unlocked(rejection),
    }
}

fn request_matches(identity: &TransferIdentity, input: &str, destination: &str, expected: Option<u64>) -> bool {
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
        let head = source.stream.get_info().await?.state.last_sequence;
        let book = source.issue_book(board).await?;
        let event = match book.transfers.saga.decide(command.clone()) {
            Ok(Some(event)) => runtime_event(event),
            Ok(None) => return Ok(false),
            Err(error) => return Err(saga_error(error)),
        };
        let ledger = event.ledger_event();
        if source
            .append_board_event_at(
                head,
                format!("trogonai.board.v1.events.{board}.issue.issues"),
                event.kind(),
                actor,
                EventEncode::encode(&ledger)?,
            )
            .await?
        {
            return Ok(true);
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
    let book = destination.issue_book(board).await?;
    let event = match book.transfers.saga.decide(command) {
        Ok(Some(event)) => runtime_event(event),
        Ok(None) | Err(TransferSagaError::DecisionConflict) => return Ok(false),
        Err(error) => return Err(saga_error(error)),
    };
    let ledger = event.ledger_event();
    destination
        .append_board_event_at(
            head,
            format!("trogonai.board.v1.events.{board}.issue.issues"),
            event.kind(),
            actor,
            EventEncode::encode(&ledger)?,
        )
        .await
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
        match append_destination_decision(
            destination,
            board,
            &lock.identity.actor,
            TransferCommand::Reject(rejection.clone()),
            head,
        )
        .await
        {
            Ok(true) => return Ok(Some(rejection)),
            Ok(false) => return Ok(None),
            Err(error) if is_key_conflict(&error) => key_conflict_rejection(lock)?,
            Err(error) => return Err(error),
        }
    };
    if append_destination_decision(
        destination,
        board,
        &lock.identity.actor,
        TransferCommand::RejectKeyConflict(rejection.clone()),
        head,
    )
    .await?
    {
        Ok(Some(rejection))
    } else {
        Ok(None)
    }
}

async fn append_arrival(
    destination: &Store,
    board: &str,
    lock: &TransferLock,
    arrival: &TransferArrival,
    suggestions: Vec<TransferredSuggestion>,
    head: u64,
) -> Result<bool> {
    let subject = format!("trogonai.board.v1.events.{board}.issue.issues");
    let book = destination.issue_book(board).await?;
    match book.transfers.saga.decide(TransferCommand::Arrive {
        source_lock: Box::new(lock.clone()),
        arrival: arrival.clone(),
    }) {
        Ok(Some(_)) => {}
        Ok(None) | Err(TransferSagaError::DecisionConflict) => return Ok(false),
        Err(error) => return Err(saga_error(error)),
    }
    let mut batch = Vec::with_capacity(suggestions.len() + 1);
    for suggestion in &suggestions {
        let event = TransferEvent::Suggestion(Box::new(suggestion.clone()));
        batch.push(SubjectEvent::encoded(
            event.kind(),
            EventEncode::encode(&event.ledger_event())?,
        ));
    }
    let event = TransferEvent::Arrived {
        transfer: arrival.transfer.clone(),
        issue: arrival.issue.clone(),
    };
    batch.push(SubjectEvent::encoded(
        event.kind(),
        EventEncode::encode(&event.ledger_event())?,
    ));
    destination
        .append_subject_batch_at(head, &subject, &lock.identity.actor, &batch)
        .await
}

async fn ensure_destination_channel(target: &Store, board: &str, channel: &ChannelPath, actor: &str) -> Result<()> {
    for _ in 0..10 {
        let head = target.stream.get_info().await?.state.last_sequence;
        let state = target.board_state(board).await?;
        if state.channels().contains(channel) {
            return Ok(());
        }
        let event = state.decide(&BoardAction::CreateChannel { path: channel.clone() })?;
        if target
            .append_board_event_at(
                head,
                format!("trogonai.board.v1.events.{board}.board.{board}"),
                event.event_type()?,
                actor,
                EventEncode::encode(&event)?,
            )
            .await?
        {
            return Ok(());
        }
    }
    Err(IssueError::RevisionConflict.into())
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

async fn destination_has_message(target: &Store, board: &str, issue_id: &str, id: &str) -> Result<bool> {
    let filter = format!("trogonai.board.v1.events.{board}.thread.>");
    let transferred_thread = format!("trogonai.board.v1.events.{board}.thread.{issue_id}");
    let mut subjects = target.stream.info_with_subjects(filter).await?;
    while let Some(entry) = subjects.next().await {
        let (subject, _) = entry?;
        if subject == transferred_thread {
            continue;
        }
        let mut sequence = 1;
        loop {
            let message = match target.stream.get_first_raw_message_by_subject(&subject, sequence).await {
                Ok(message) => message,
                Err(error) if error.kind() == async_nats::jetstream::stream::RawMessageErrorKind::NoMessageFound => {
                    break;
                }
                Err(error) => return Err(error.into()),
            };
            let kind = message
                .headers
                .get(TROGON_EVENT_TYPE)
                .map(|value| value.as_str())
                .unwrap_or_default();
            if let EventDecodeOutcome::Decoded(event) =
                <ThreadEvent as EventDecode>::decode(EventData::new(kind, &message.payload))?
                && event.message().is_some_and(|message| message.id == id)
            {
                return Ok(true);
            }
            sequence = message.sequence + 1;
        }
    }
    Ok(false)
}

struct Acceptance {
    arrival: TransferArrival,
    suggestions: Vec<TransferredSuggestion>,
}

enum DestinationPlan {
    Accept(Box<Acceptance>),
    Reject(Rejection),
}

impl Store {
    pub(super) async fn apply_transfer(
        &self,
        board: &str,
        callers: &impl BoardCallers,
        input: &str,
        destination: &str,
        expected: Option<u64>,
        key: &str,
    ) -> Result<TransferReceipt> {
        crate::board_id(board)?;
        crate::board_id(destination)?;
        ensure!(
            board != destination && !key.trim().is_empty() && key.len() <= 512,
            IssueError::Invalid("issue transfer destination or key")
        );
        let request = TransferRequest {
            board,
            destination,
            input,
            expected,
            key,
        };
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
            return self.resume_request(source, target, callers, &request, retry).await;
        }
        if let Some(transfer) = source_book
            .transfers
            .receipts
            .get(&actor)
            .and_then(|receipts| receipts.get(key))
        {
            ensure!(
                request_matches(&transfer.identity(), input, destination, expected),
                IssueError::KeyConflict
            );
            self.ensure_transfer_readable(source, target, callers, transfer).await?;
            return Ok(transfer.receipt.clone());
        }
        let target_book = target.issue_book(destination).await?;
        if let Some(retry) = target_book.transfers.saga.retry(&actor, key) {
            ensure!(retry_source_board(&retry) == board, IssueError::KeyConflict);
        }

        let mut committed = None;
        for _ in 0..10 {
            let head = source.stream.get_info().await?.state.last_sequence;
            let book = source.issue_book(board).await?;
            if let Some(retry) = book.transfers.saga.retry(&actor, key) {
                return self.resume_request(source, target, callers, &request, retry).await;
            }
            let source_board = source.board_state(board).await?;
            let target_board = target.board_state(destination).await?;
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
            let discussion = source.thread_state(board, &issue.id).await?;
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
            let lock = TransferLock::new(
                identity,
                issue.clone(),
                home.0,
                home.1,
                clock_ms()?.saturating_add(TRANSFER_LOCK_TIMEOUT_MS),
            )
            .map_err(saga_error)?;
            let event = runtime_event(TransferSagaEvent::Locked(lock.clone()));
            match book.transfers.saga.decide(TransferCommand::Lock(lock.clone())) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    committed = Some(lock);
                    break;
                }
                Err(error) => return Err(saga_error(error)),
            }
            let ledger = event.ledger_event();
            if source
                .append_board_event_at(
                    head,
                    format!("trogonai.board.v1.events.{board}.issue.issues"),
                    event.kind(),
                    &actor,
                    EventEncode::encode(&ledger)?,
                )
                .await?
            {
                committed = Some(lock);
                break;
            }
        }
        let lock = committed.ok_or(IssueError::RevisionConflict)?;
        self.resume_request(source, target, callers, &request, TransferRetry::Pending(lock))
            .await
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
                    request_matches(&lock.identity, request.input, destination, request.expected),
                    IssueError::KeyConflict
                );
                let source_board = source.board_state(board).await?;
                let target_board = target.board_state(destination).await?;
                let who = callers.caller(board).await?.ok_or(AccessError::Denied)?;
                let to = callers.caller(destination).await?.ok_or(AccessError::Denied)?;
                ensure!(
                    can_read(&source_board, &who.access, &lock.issue.data.channel)
                        && can_read(&target_board, &to.access, &lock.issue.data.channel),
                    IssueError::Missing
                );
                self.resume_lock(source, target, callers, &lock).await
            }
            TransferRetry::Accepted(transfer) => {
                ensure!(
                    request_matches(&transfer.identity(), request.input, destination, request.expected),
                    IssueError::KeyConflict
                );
                self.ensure_transfer_readable(source, target, callers, &transfer)
                    .await?;
                let book = source.issue_book(board).await?;
                match book.transfers.saga.lock(&transfer.id()).cloned() {
                    Some(lock) => self.resume_lock(source, target, callers, &lock).await,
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
                    request_matches(&transfer.identity(), request.input, destination, request.expected),
                    IssueError::KeyConflict
                );
                self.ensure_transfer_readable(source, target, callers, &transfer)
                    .await?;
                retry_content(|| {
                    self.retire_transfer_content(
                        board,
                        &transfer.receipt.source.id,
                        transfer.receipt.transfer_id.as_str(),
                        transfer.receipt.revision,
                    )
                })
                .await?;
                Ok(transfer.receipt)
            }
            TransferRetry::Rejected(rejection) => {
                ensure!(
                    request_matches(&rejection.identity, request.input, destination, request.expected),
                    IssueError::KeyConflict
                );
                self.finish_rejected(source, &rejection).await?;
                Err(rejection_error(&rejection))
            }
            TransferRetry::Unlocked(rejection) => {
                ensure!(
                    request_matches(&rejection.identity, request.input, destination, request.expected),
                    IssueError::KeyConflict
                );
                retry_content(|| {
                    self.discard_transfer_content(
                        &rejection.identity.destination_board,
                        &rejection.identity.source.id,
                        rejection.id.as_str(),
                    )
                })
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
                    retry_content(|| {
                        self.retire_transfer_content(
                            board,
                            &transfer.receipt.source.id,
                            transfer.receipt.transfer_id.as_str(),
                            transfer.receipt.revision,
                        )
                    })
                    .await?;
                    Ok(transfer.receipt)
                }
                Some(TransferRetry::Rejected(rejection)) => {
                    self.finish_rejected(source, &rejection).await?;
                    Err(rejection_error(&rejection))
                }
                Some(TransferRetry::Unlocked(rejection)) => {
                    retry_content(|| {
                        self.discard_transfer_content(
                            &rejection.identity.destination_board,
                            &rejection.identity.source.id,
                            rejection.id.as_str(),
                        )
                    })
                    .await?;
                    Err(rejection_error(&rejection))
                }
                _ => Err(IssueError::RevisionConflict.into()),
            };
        };
        source.start_transfer_process(current).await?;
        if let Some(TransferDecision::Rejected(rejection)) = source_book.transfers.saga.decision(&current.id) {
            let rejection = rejection.clone();
            self.finish_rejected(source, &rejection).await?;
            return Err(rejection_error(&rejection));
        }
        self.fence_transfer_content(board, &current.issue.id, current.id.as_str())
            .await?;
        let decision = self
            .ensure_destination_decision(source, target, callers, current)
            .await?;
        match decision {
            TransferDecision::Accepted(arrival) => {
                self.finish_accepted(source, target, current, &arrival).await?;
                Ok(arrival.transfer.receipt)
            }
            TransferDecision::Rejected(rejection) => {
                self.finish_rejected(source, &rejection).await?;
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
            can_read(&source.board_state(board).await?, &who.access, &transfer.channel)
                && can_read(&target.board_state(destination).await?, &to.access, &transfer.channel),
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
            let head = target.stream.get_info().await?.state.last_sequence;
            let target_book = target.issue_book(destination).await?;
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
                if let Some(rejection) = append_rejection_for_lock(target, destination, lock, head, rejection).await? {
                    return Ok(TransferDecision::Rejected(rejection));
                }
                continue;
            }
            let revision = lock
                .issue
                .revision
                .checked_add(1)
                .ok_or(IssueError::Invalid("issue revision overflow"))?;
            let prepared = match prepare_content(|| {
                self.prepare_transfer_content(source, board, destination, &lock.issue.id, lock.id.as_str(), revision)
            })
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
                        if let Some(rejection) =
                            append_rejection_for_lock(target, destination, lock, head, rejection).await?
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
            ensure!(
                source_book.transfers.saga.lock(&lock.id).is_some(),
                IssueError::RevisionConflict
            );
            match self
                .plan_destination(source, target, callers, &source_book, &target_book, lock)
                .await?
            {
                DestinationPlan::Accept(acceptance) => {
                    let Acceptance { arrival, suggestions } = *acceptance;
                    ensure_destination_channel(target, destination, &arrival.transfer.channel, &lock.identity.actor)
                        .await?;
                    match append_arrival(target, destination, lock, &arrival, suggestions, head).await {
                        Ok(true) => return Ok(TransferDecision::Accepted(arrival)),
                        Ok(false) => {}
                        Err(error) if is_key_conflict(&error) => {
                            let rejection = key_conflict_rejection(lock)?;
                            if let Some(rejection) =
                                append_rejection_for_lock(target, destination, lock, head, rejection).await?
                            {
                                return Ok(TransferDecision::Rejected(rejection));
                            }
                        }
                        Err(error) => return Err(error),
                    }
                }
                DestinationPlan::Reject(reason) => {
                    let rejection =
                        TransferRejection::new(lock.identity.clone(), reason.as_str()).map_err(saga_error)?;
                    if let Some(rejection) =
                        append_rejection_for_lock(target, destination, lock, head, rejection).await?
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
        source_book: &Book,
        target_book: &Book,
        lock: &TransferLock,
    ) -> Result<DestinationPlan> {
        let board = lock.identity.source.board.as_str();
        let destination = &lock.identity.destination_board;
        let caller = callers.caller(destination).await?.ok_or(AccessError::Denied)?;
        ensure!(caller.actor() == lock.identity.actor, AccessError::Denied);
        let target_board = target.board_state(destination).await?;
        let permissions = target_board
            .resolve(&caller.access, &lock.issue.data.channel)
            .permissions;
        if !permissions.contains(&Permission::Read)
            || !(permissions.contains(&Permission::Manage) || permissions.contains(&Permission::Post))
        {
            return Ok(DestinationPlan::Reject(Rejection::AccessDenied));
        }
        if target_book.issues.contains_key(&lock.issue.id) {
            return Ok(DestinationPlan::Reject(Rejection::IssueCollision));
        }
        if target
            .thread_state(destination, &lock.issue.id)
            .await?
            .channel
            .is_some()
        {
            return Ok(DestinationPlan::Reject(Rejection::ThreadCollision));
        }
        let discussion = source.thread_state(board, &lock.issue.id).await?;
        if discussion.messages.len() > 1 {
            for id in discussion
                .messages
                .iter()
                .map(|entry| &entry.id)
                .filter(|id| *id != &lock.issue.id)
            {
                if destination_has_message(target, destination, &lock.issue.id, id).await? {
                    return Ok(DestinationPlan::Reject(Rejection::MessageConflict));
                }
            }
        }
        let mut next = lock.issue.clone();
        next.pinned = false;
        next.number = match target_book.next_number() {
            Ok(number) => number,
            Err(_) => return Ok(DestinationPlan::Reject(Rejection::Invalid)),
        };
        next.revision = match next.revision.checked_add(1) {
            Some(revision) => revision,
            None => return Ok(DestinationPlan::Reject(Rejection::Invalid)),
        };
        next.updated_at_ms = clock_ms()?;
        if metadata(&mut next, &source_book.catalog, &target_book.catalog).is_err() {
            return Ok(DestinationPlan::Reject(Rejection::Invalid));
        }
        let suggestions = match source_book.suggestions.transfer(
            board,
            destination,
            &next,
            &target_book.catalog,
            &lock.identity.actor,
        ) {
            Ok(suggestions) => suggestions,
            Err(_) => return Ok(DestinationPlan::Reject(Rejection::Invalid)),
        };
        let receipt = TransferReceipt {
            transfer_id: lock.id.clone(),
            source: lock.identity.source.clone(),
            destination: IssueLocation {
                board: destination.clone(),
                id: next.id.clone(),
                number: next.number,
            },
            revision: next.revision,
        };
        let transfer = match Transfer::from_lock(lock, receipt) {
            Ok(transfer) => transfer,
            Err(_) => return Ok(DestinationPlan::Reject(Rejection::Invalid)),
        };
        let arrival = match TransferArrival::new(transfer, next) {
            Ok(arrival) => arrival,
            Err(_) => return Ok(DestinationPlan::Reject(Rejection::Invalid)),
        };
        Ok(DestinationPlan::Accept(Box::new(Acceptance { arrival, suggestions })))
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
        let activate = retry_content(|| {
            self.activate_transfer_content(
                &transfer.receipt.destination.board,
                &transfer.receipt.destination.id,
                transfer.receipt.transfer_id.as_str(),
                transfer.receipt.revision,
            )
        })
        .await;
        if let Err(error) = activate {
            if !matches!(
                error.downcast_ref::<super::content::ContentError>(),
                Some(super::content::ContentError::NotPrepared)
            ) {
                return Err(error);
            }
            prepare_content(|| {
                self.prepare_transfer_content(
                    source,
                    board,
                    &transfer.receipt.destination.board,
                    &transfer.receipt.destination.id,
                    transfer.receipt.transfer_id.as_str(),
                    transfer.receipt.revision,
                )
            })
            .await?;
            retry_content(|| {
                self.activate_transfer_content(
                    &transfer.receipt.destination.board,
                    &transfer.receipt.destination.id,
                    transfer.receipt.transfer_id.as_str(),
                    transfer.receipt.revision,
                )
            })
            .await?;
        }
        self.record_ownership(source, target, transfer).await?;
        self.relocate_relationships(source, target, transfer).await?;
        append_source_command(
            source,
            board,
            &lock.identity.actor,
            TransferCommand::Depart(transfer.clone()),
        )
        .await?;
        retry_content(|| {
            self.retire_transfer_content(
                board,
                &transfer.receipt.source.id,
                transfer.receipt.transfer_id.as_str(),
                transfer.receipt.revision,
            )
        })
        .await?;
        Ok(())
    }

    pub(super) async fn finish_rejected(&self, source: &Store, rejection: &TransferRejection) -> Result<()> {
        let board = rejection.identity.source.board.as_str();
        append_source_command(
            source,
            board,
            &rejection.identity.actor,
            TransferCommand::Reject(rejection.clone()),
        )
        .await?;
        append_source_command(
            source,
            board,
            &rejection.identity.actor,
            TransferCommand::Unlock(rejection.clone()),
        )
        .await?;
        retry_content(|| {
            self.discard_transfer_content(
                &rejection.identity.destination_board,
                &rejection.identity.source.id,
                rejection.id.as_str(),
            )
        })
        .await?;
        Ok(())
    }

    async fn record_ownership(&self, source: &Store, target: &Store, transfer: &Transfer) -> Result<()> {
        let board = transfer.receipt.source.board.as_str();
        let id = &transfer.receipt.source.id;
        let location = v1::IssueLocation {
            board: transfer.home.clone(),
            id: id.clone(),
            number: transfer.home_number,
        }
        .encode_to_vec();
        let owner = super::proto::transfer_to_proto(transfer).encode_to_vec();
        for (store, home_board) in [(source, board), (target, transfer.receipt.destination.board.as_str())] {
            write_last_proto(
                store,
                format!("trogonai.board.v1.events.{home_board}.issue_home.{id}"),
                "issue.home",
                &transfer.actor,
                &location,
            )
            .await?;
        }
        let owner_subject = format!("trogonai.board.v1.events.{}.issue_owner.{id}", transfer.home);
        let mut stores = vec![source, target];
        if transfer.home != board && transfer.home != transfer.receipt.destination.board {
            stores.push(self.for_board(&transfer.home).await?);
        }
        for store in stores {
            write_owner_if_newer(store, owner_subject.clone(), &transfer.actor, transfer, &owner).await?;
        }
        Ok(())
    }

    async fn relocate_relationships(&self, source: &Store, target: &Store, transfer: &Transfer) -> Result<()> {
        super::relationships::relocate(source, target, transfer).await
    }
}

async fn write_last_proto(
    store: &Store,
    subject: String,
    kind: &'static str,
    actor: &str,
    payload: &[u8],
) -> Result<()> {
    if let Ok(existing) = store.stream.get_last_raw_message_by_subject(&subject).await
        && existing.payload.as_ref() == payload
    {
        return Ok(());
    }
    for _ in 0..10 {
        let head = store.stream.get_info().await?.state.last_sequence;
        if store
            .append_board_event_at(head, subject.clone(), kind, actor, payload.to_vec())
            .await?
        {
            return Ok(());
        }
    }
    Err(IssueError::RevisionConflict.into())
}

async fn write_owner_if_newer(
    store: &Store,
    subject: String,
    actor: &str,
    transfer: &Transfer,
    payload: &[u8],
) -> Result<()> {
    for _ in 0..10 {
        let head = store.stream.get_info().await?.state.last_sequence;
        if let Some(existing) = last_proto::<v1::Transfer>(&store.stream, subject.clone()).await? {
            let existing = super::proto::transfer_from_proto(&existing)?;
            if existing.receipt.revision >= transfer.receipt.revision {
                return Ok(());
            }
        }
        if store
            .append_board_event_at(head, subject.clone(), "issue.owner", actor, payload.to_vec())
            .await?
        {
            return Ok(());
        }
    }
    Err(IssueError::RevisionConflict.into())
}
