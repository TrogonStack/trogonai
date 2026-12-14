//! Host-bound external completion admission over the portable journal.

use std::future::Future;
use std::sync::Arc;
use std::task::Poll;

use futures_util::future::{Either, poll_fn, select};

use trogonai_harness_agent::external_work::{
    DeliveryId, DispatchState, ExternalAcceptance, ExternalDelivery, ExternalDispatchAuthority,
    ExternalDispatchTransition, ExternalLookup, ExternalOperation, ExternalOperationId, ExternalReceipt,
    ExternalRegistration, ExternalTransport, ExternalTransportError, ExternalWorkError, MAX_EXTERNAL_RESULT_BYTES,
    PendingExternalResult, ProducerId, RegisteredOperation,
};
use trogonai_harness_agent::portable_journal::{Journal, JournalError, JournalEvent, JournalToolResult};
use trogonai_harness_host::handoff::{ClaimAccess, HandoffError, HandoffStore, WorkerClaim};
use trogonai_harness_host::journal::{JournalId, JournalStoreError};

use crate::worker_handoff::WorkerAuthority;

/// A producer/session binding installed by an admitted host transport.
#[derive(Clone)]
pub struct ExternalInbox {
    store: Arc<dyn HandoffStore>,
    id: JournalId,
    producer: ProducerId,
}

impl ExternalInbox {
    /// Binds ingress independently of a worker's execution lifetime.
    #[must_use]
    pub fn new(store: Arc<dyn HandoffStore>, id: JournalId, producer: ProducerId) -> Self {
        Self { store, id, producer }
    }

    /// Registers an operation under the current worker's recorded intent.
    ///
    /// A store that could not decide (a lock wait that ran out under load, or
    /// an append it may have kept without acknowledging) is asked again a
    /// bounded number of times: an exact retry reopens the journal and finds
    /// the operation if the first attempt stored it. The attempts are bounded
    /// because the inbox has no cancellation or timer of its own, and a
    /// cancelled store stays undecided.
    pub async fn register(&self, claim: &WorkerClaim, operation: RegisteredOperation) -> Result<(), ExternalWorkError> {
        for _ in 1..REGISTER_ATTEMPTS {
            match self.register_once(claim, operation.clone()).await {
                Err(error) if undecided(&error) => yield_once().await,
                result => return result,
            }
        }
        self.register_once(claim, operation).await
    }

    async fn register_once(
        &self,
        claim: &WorkerClaim,
        operation: RegisteredOperation,
    ) -> Result<(), ExternalWorkError> {
        let mut journal = self.claimed_journal(claim).await?;
        if let Some(existing) = journal
            .state()
            .external_operations()
            .iter()
            .find(|existing| existing.registration().id == operation.id)
        {
            return if existing.producer() == &self.producer && existing.registration() == &operation {
                Ok(())
            } else {
                Err(ExternalWorkError::Conflict)
            };
        }
        persist(
            &mut journal,
            JournalEvent::ExternalOperationRegistered(ExternalRegistration {
                producer: self.producer.clone(),
                operation,
            }),
        )
        .await
    }

    /// Acknowledges one stable delivery only after its exact result is durable.
    pub async fn accept(
        &self,
        operation: &ExternalOperationId,
        delivery: DeliveryId,
        result: JournalToolResult,
    ) -> Result<ExternalReceipt, ExternalWorkError> {
        if !result.images.is_empty() || !result.stored_images.is_empty() {
            return Err(ExternalWorkError::Unsupported);
        }
        if result.output.len() > MAX_EXTERNAL_RESULT_BYTES {
            return Err(ExternalWorkError::TooLarge);
        }
        let mut journal = Journal::open(self.store.clone(), self.id.clone()).await?;
        let registered = journal
            .state()
            .external_operations()
            .iter()
            .find(|registered| registered.producer() == &self.producer && &registered.registration().id == operation)
            .ok_or(ExternalWorkError::UnknownOperation)?;
        if let Some(existing) = registered.accepted_result() {
            return if existing.receipt.delivery == delivery && existing.result == result {
                Ok(existing.receipt.clone())
            } else {
                Err(ExternalWorkError::Conflict)
            };
        }
        if registered.is_closed() {
            return Err(ExternalWorkError::Invalid);
        }
        persist(
            &mut journal,
            JournalEvent::ExternalResultAccepted(ExternalDelivery {
                producer: self.producer.clone(),
                operation: operation.clone(),
                delivery,
                result,
            }),
        )
        .await?;
        journal
            .state()
            .external_operations()
            .iter()
            .find(|registered| registered.producer() == &self.producer && &registered.registration().id == operation)
            .and_then(|registered| registered.accepted_result())
            .map(|accepted| accepted.receipt.clone())
            .ok_or(ExternalWorkError::Invalid)
    }

    /// Reloads accepted completion inputs without admitting provider activity.
    pub async fn pending(&self) -> Result<Vec<PendingExternalResult>, ExternalWorkError> {
        let journal = Journal::open(self.store.clone(), self.id.clone()).await?;
        Ok(journal
            .state()
            .pending_external_results()
            .filter(|pending| pending.receipt.producer == self.producer)
            .cloned()
            .collect())
    }

    /// Applies a retained completion once through the current claimed journal.
    pub async fn apply_result(&self, claim: &WorkerClaim, receipt: &ExternalReceipt) -> Result<(), ExternalWorkError> {
        if receipt.producer != self.producer {
            return Err(ExternalWorkError::Invalid);
        }
        let mut journal = self.claimed_journal(claim).await?;
        let registered = journal
            .state()
            .external_operations()
            .iter()
            .find(|registered| {
                registered.producer() == &self.producer && registered.registration().id == receipt.operation
            })
            .ok_or(ExternalWorkError::UnknownOperation)?;
        if registered.accepted_result().map(|accepted| &accepted.receipt) != Some(receipt) {
            return Err(ExternalWorkError::Invalid);
        }
        if registered.is_applied() {
            return Ok(());
        }
        persist(&mut journal, JournalEvent::ExternalResultApplied(receipt.clone())).await
    }

    /// Reads retained dispatch evidence without scheduling or sending work.
    pub async fn dispatch_status(&self, operation: &ExternalOperationId) -> Result<DispatchState, ExternalWorkError> {
        let journal = Journal::open(self.store.clone(), self.id.clone()).await?;
        Ok(self.bound_operation(&journal, operation)?.dispatch_state())
    }

    /// Admits one explicit dispatch only after its attempt is durably acknowledged.
    pub async fn dispatch(
        &self,
        claim: &WorkerClaim,
        operation: &ExternalOperationId,
        transport: &dyn ExternalTransport,
    ) -> Result<DispatchState, ExternalWorkError> {
        self.check_transport(transport)?;
        let mut journal = self.claimed_journal(claim).await?;
        let registered = self.bound_operation(&journal, operation)?;
        let state = registered.dispatch_state();
        match state {
            DispatchState::Accepted(_) | DispatchState::Completed => return Ok(state),
            DispatchState::Attempted | DispatchState::Indeterminate => {
                return Err(ExternalWorkError::NeedsReconciliation);
            }
            DispatchState::Prepared | DispatchState::ReconciledAbsent => {}
        }
        if registered.is_closed() {
            return Err(ExternalWorkError::Invalid);
        }
        let registered = registered.registration().clone();
        self.transition(&mut journal, operation, DispatchState::Attempted)
            .await?;
        let authority = WorkerAuthority {
            store: self.store.clone(),
            claim: claim.clone(),
        };
        let outcome = run_transport(
            self.store.as_ref(),
            claim,
            transport.dispatch_claimed(&registered, &authority),
        )
        .await?;
        let next = match outcome {
            Ok(acceptance) => {
                self.validate_acceptance(&registered, &acceptance)?;
                DispatchState::Accepted(acceptance)
            }
            Err(_) => DispatchState::Indeterminate,
        };
        self.transition(&mut journal, operation, next.clone())
            .await
            .map_err(unacknowledged_transition)?;
        Ok(next)
    }

    /// Reconciles an uncertain attempt through the host-admitted service binding.
    pub async fn reconcile(
        &self,
        claim: &WorkerClaim,
        operation: &ExternalOperationId,
        transport: &dyn ExternalTransport,
    ) -> Result<DispatchState, ExternalWorkError> {
        self.check_transport(transport)?;
        let mut journal = self.claimed_journal(claim).await?;
        let registered = self.bound_operation(&journal, operation)?;
        let state = registered.dispatch_state();
        match state {
            DispatchState::Accepted(_) | DispatchState::Completed | DispatchState::ReconciledAbsent => {
                return Ok(state);
            }
            DispatchState::Prepared => return Err(ExternalWorkError::Invalid),
            DispatchState::Attempted | DispatchState::Indeterminate => {}
        }
        if registered.is_closed() {
            return Err(ExternalWorkError::Invalid);
        }
        let registered = registered.registration().clone();
        let authority = WorkerAuthority {
            store: self.store.clone(),
            claim: claim.clone(),
        };
        let lookup = run_transport(
            self.store.as_ref(),
            claim,
            transport.lookup_claimed(&registered, &authority),
        )
        .await?;
        let next = match lookup {
            Ok(ExternalLookup::Accepted(acceptance)) => {
                self.validate_acceptance(&registered, &acceptance)?;
                DispatchState::Accepted(acceptance)
            }
            Ok(ExternalLookup::Absent) => DispatchState::ReconciledAbsent,
            Ok(ExternalLookup::Unknown) | Err(_) => DispatchState::Indeterminate,
        };
        if next != state {
            self.transition(&mut journal, operation, next.clone())
                .await
                .map_err(unacknowledged_transition)?;
        }
        Ok(next)
    }

    fn bound_operation<'a>(
        &self,
        journal: &'a Journal,
        operation: &ExternalOperationId,
    ) -> Result<&'a ExternalOperation, ExternalWorkError> {
        journal
            .state()
            .external_operations()
            .iter()
            .find(|registered| registered.producer() == &self.producer && &registered.registration().id == operation)
            .ok_or(ExternalWorkError::UnknownOperation)
    }

    fn check_transport(&self, transport: &dyn ExternalTransport) -> Result<(), ExternalWorkError> {
        if transport.producer() != &self.producer {
            return Err(ExternalWorkError::Invalid);
        }
        Ok(())
    }

    fn validate_acceptance(
        &self,
        operation: &RegisteredOperation,
        acceptance: &ExternalAcceptance,
    ) -> Result<(), ExternalWorkError> {
        if acceptance.producer != self.producer
            || acceptance.operation != operation.id
            || acceptance.request_digest != operation.request_digest
        {
            return Err(ExternalWorkError::Invalid);
        }
        Ok(())
    }

    async fn transition(
        &self,
        journal: &mut Journal,
        operation: &ExternalOperationId,
        state: DispatchState,
    ) -> Result<(), ExternalWorkError> {
        persist(
            journal,
            JournalEvent::ExternalDispatchChanged(ExternalDispatchTransition {
                producer: self.producer.clone(),
                operation: operation.clone(),
                state,
            }),
        )
        .await
    }

    async fn claimed_journal(&self, claim: &WorkerClaim) -> Result<Journal, ExternalWorkError> {
        if claim.journal_id() != &self.id {
            return Err(ExternalWorkError::Invalid);
        }
        self.store.confirm_claim(claim, ClaimAccess::Execution).await?;
        Ok(Journal::open(
            Arc::new(WorkerAuthority {
                store: self.store.clone(),
                claim: claim.clone(),
            }),
            self.id.clone(),
        )
        .await?)
    }
}

enum TransportStep<T> {
    Confirm,
    Completed(T),
    Recheck,
}

async fn run_transport<T>(
    store: &dyn HandoffStore,
    claim: &WorkerClaim,
    future: impl Future<Output = Result<T, ExternalTransportError>>,
) -> Result<Result<T, ExternalTransportError>, ExternalWorkError> {
    let mut future = std::pin::pin!(future);
    let mut completed = None;
    loop {
        let step = {
            let guarded = Box::pin(poll_fn(|cx| {
                match store.check(claim) {
                    Ok(()) => {}
                    Err(HandoffError::Storage(JournalStoreError::Unavailable)) => {
                        return Poll::Ready(Ok(TransportStep::Confirm));
                    }
                    Err(error) => {
                        return Poll::Ready(Err(ExternalWorkError::Authority(error)));
                    }
                }
                if completed.is_none()
                    && let Poll::Ready(value) = future.as_mut().poll(cx)
                {
                    completed = Some(value);
                }
                match store.check(claim) {
                    Ok(()) => match completed.take() {
                        Some(value) => Poll::Ready(Ok(TransportStep::Completed(value))),
                        None => Poll::Pending,
                    },
                    Err(HandoffError::Storage(JournalStoreError::Unavailable)) => {
                        Poll::Ready(Ok(TransportStep::Confirm))
                    }
                    Err(error) => Poll::Ready(Err(ExternalWorkError::Authority(error))),
                }
            }));
            match select(guarded, Box::pin(store.revoked(claim))).await {
                Either::Left((step, observer)) => {
                    drop(observer);
                    step
                }
                Either::Right(((), guarded)) => {
                    drop(guarded);
                    match store.check(claim) {
                        Ok(()) => Ok(TransportStep::Recheck),
                        Err(HandoffError::Storage(JournalStoreError::Unavailable)) => Ok(TransportStep::Confirm),
                        Err(error) => Err(ExternalWorkError::Authority(error)),
                    }
                }
            }
        }?;
        match step {
            TransportStep::Completed(value) => return Ok(value),
            TransportStep::Confirm => {
                store.confirm_claim(claim, ClaimAccess::Execution).await?;
            }
            TransportStep::Recheck => {}
        }
        yield_once().await;
    }
}

/// How many times one registration asks the store before an undecided
/// answer becomes the caller's error.
const REGISTER_ATTEMPTS: usize = 3;

/// Whether the store only failed to decide, so an exact retry is safe and may
/// succeed: a refusal, conflict, or bound is final.
fn undecided(error: &ExternalWorkError) -> bool {
    matches!(
        error,
        ExternalWorkError::Authority(HandoffError::Storage(JournalStoreError::Unavailable))
            | ExternalWorkError::Journal(JournalError::Store(JournalStoreError::Unavailable))
            | ExternalWorkError::Indeterminate(JournalError::Unacknowledged)
    )
}

async fn yield_once() {
    let mut pending = true;
    poll_fn(|cx| {
        if std::mem::take(&mut pending) {
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
}

fn unacknowledged_transition(error: ExternalWorkError) -> ExternalWorkError {
    match error {
        ExternalWorkError::Indeterminate(_) | ExternalWorkError::Authority(_) => error,
        ExternalWorkError::Journal(error) => ExternalWorkError::Indeterminate(error),
        ExternalWorkError::TooLarge => ExternalWorkError::Indeterminate(JournalError::TooLarge),
        _ => ExternalWorkError::Indeterminate(JournalError::Invalid),
    }
}

async fn persist(journal: &mut Journal, event: JournalEvent) -> Result<(), ExternalWorkError> {
    match journal.append(event).await {
        Ok(_) => Ok(()),
        Err(error)
            if journal.is_poisoned()
                && !matches!(
                    error,
                    JournalError::Store(JournalStoreError::Fenced | JournalStoreError::ConflictingAppend)
                ) =>
        {
            Err(ExternalWorkError::Indeterminate(error))
        }
        Err(JournalError::TooLarge) => Err(ExternalWorkError::TooLarge),
        Err(JournalError::Invalid | JournalError::Order) => Err(ExternalWorkError::Invalid),
        Err(error) => Err(error.into()),
    }
}

#[async_trait::async_trait(?Send)]
impl ExternalDispatchAuthority for WorkerAuthority {
    fn check(&self) -> Result<(), HandoffError> {
        self.store.check(&self.claim)
    }

    async fn confirm(&self) -> Result<(), HandoffError> {
        self.store.confirm_claim(&self.claim, ClaimAccess::Execution).await
    }
}
