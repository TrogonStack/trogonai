//! Worker claims, settlements and scope policy on the journal's own stream.
//!
//! Every decision reads the head and the authority it names, decides on a
//! [`Transaction`], and publishes the new authority guarded on that head, so
//! a decision commits only against the state it read, and a claimed write
//! lands only while its claim is the one the authority names.

use std::future::Future;
use std::sync::Arc;
use std::sync::mpsc;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use tokio::runtime::{Handle, RuntimeFlavor};
use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryTarget, Settlement, WorkerAdmissionId,
    WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim,
};
use trogonai_harness_host::journal::{JournalCursor, JournalId, JournalLoad, JournalStoreError, LoadBounds};
use trogonai_harness_host::scope_lifecycle::{
    ScopeAdminError, ScopeAdminStore, ScopeChange, ScopeChangeReceipt, ScopeStatus,
};
use trogonai_harness_types::UnixMillis;
use trogonai_harness_types::hash::ContentHash;

use async_nats::jetstream::consumer::{DeliverPolicy, pull};

use super::{Inner, JetStreamJournalStore, Needs, Step, Subjects, View, append_step, checkpoint_step};
use crate::authority::Transaction;
use crate::constants::{CHECK_TIMEOUT, REVOCATION_POLL};
use crate::record;

impl Inner {
    /// Runs `decide` on a fresh transaction per attempt and publishes the
    /// authority it changed. A decision may change state and still refuse,
    /// as an observed expiry does; the refusal is answered once it is durable.
    async fn transact<T, E>(
        &self,
        id: &JournalId,
        prefix: Option<LoadBounds>,
        mut decide: impl FnMut(&mut Transaction<'_>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<JournalStoreError>,
    {
        let subjects = self.subjects(id);
        let needs = Needs {
            authority: true,
            prefix,
        };
        let (result, _) = self
            .guarded(&subjects, needs, |view| {
                let mut transaction = self.transaction(id, view);
                let result = decide(&mut transaction);
                if !transaction.write {
                    return Ok(Step::Done(result));
                }
                Ok(Step::Write {
                    subject: subjects.authority.clone(),
                    headers: record::headers(
                        JournalCursor {
                            epoch: transaction.epoch,
                            ..view.head.cursor
                        },
                        view.head.retry,
                        None,
                    ),
                    payload: self.encode(&transaction)?,
                    then: result,
                })
            })
            .await?;
        result
    }

    fn transaction<'a>(&self, id: &'a JournalId, view: &'a View) -> Transaction<'a> {
        Transaction {
            id,
            authority: view.authority.clone(),
            epoch: view.head.cursor.epoch,
            cursor: view.head.cursor,
            prefix: view.prefix.as_ref(),
            sampled: UnixMillis::from_system_time(self.clock.now()),
            write: false,
        }
    }

    fn encode(&self, transaction: &Transaction<'_>) -> Result<Bytes, JournalStoreError> {
        let payload = serde_json::to_vec(&transaction.authority).map_err(|_| JournalStoreError::Invalid)?;
        if payload.len() > self.max_record_bytes {
            return Err(JournalStoreError::TooLarge);
        }
        Ok(payload.into())
    }

    /// Reads the authority without deciding anything.
    async fn read<T>(
        &self,
        id: &JournalId,
        read: impl Fn(&Transaction<'_>) -> Result<T, HandoffError>,
    ) -> Result<T, HandoffError> {
        self.transact(id, None, |transaction| read(transaction)).await
    }

    async fn check_current(&self, claim: &WorkerClaim, execution: bool) -> Result<(), HandoffError> {
        self.transact(claim.journal_id(), None, |transaction| {
            transaction.current(claim, execution)
        })
        .await
    }

    /// Confirms `claim` and retains the clock's high-water, answering the
    /// confirmed prefix when `bounds` asks for it, all from one read.
    async fn confirm(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: Option<LoadBounds>,
    ) -> Result<Option<JournalLoad>, HandoffError> {
        self.transact(claim.journal_id(), bounds, |transaction| {
            transaction.authority.owns(transaction.id, transaction.epoch, claim)?;
            let previous = transaction.authority.last_clock;
            let now = transaction.now()?;
            if now >= claim.deadline() {
                transaction.persist();
                return Err(HandoffError::Deadline);
            }
            if access == ClaimAccess::Execution {
                if !claim.can_execute() {
                    return Err(HandoffError::RecoveryExhausted);
                }
                if transaction
                    .authority
                    .claims
                    .last()
                    .is_some_and(|receipt| receipt.target.is_some())
                {
                    return Err(HandoffError::RecoveryRequired);
                }
            }
            if transaction.authority.last_clock != previous {
                transaction.persist();
            }
            Ok(transaction.prefix.cloned())
        })
        .await
    }

    async fn is_revoked(self: Arc<Self>, claim: WorkerClaim) -> Result<bool, HandoffError> {
        self.read(claim.journal_id(), |transaction| {
            Ok(transaction.authority.revokes(transaction.id, transaction.epoch, &claim))
        })
        .await
    }

    async fn revoked(self: Arc<Self>, claim: WorkerClaim) {
        let subjects = self.subjects(claim.journal_id());
        loop {
            let view = match self.view(&subjects, Needs::AUTHORITY).await {
                Ok(Some(view)) => view,
                Ok(None) => continue,
                Err(_) => return,
            };
            if view
                .authority
                .revokes(claim.journal_id(), view.head.cursor.epoch, &claim)
            {
                return;
            }
            // Every record after the head just read is delivered, so the one
            // that revokes the claim cannot land unseen between the read and
            // the wait. The poll still re-reads when nothing lands.
            let next = self
                .stream
                .create_consumer(pull::OrderedConfig {
                    filter_subject: subjects.records.clone(),
                    deliver_policy: DeliverPolicy::ByStartSequence {
                        start_sequence: view.head.guard + 1,
                    },
                    ..Default::default()
                })
                .await;
            let Ok(mut records) = (match next {
                Ok(consumer) => consumer.messages().await.map_err(drop),
                Err(_) => Err(()),
            }) else {
                return;
            };
            let _ = tokio::time::timeout(REVOCATION_POLL, records.next()).await;
        }
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        if !claim.can_execute() && outcome != Settlement::Failed {
            return Err(HandoffError::Invalid);
        }
        self.transact(claim.journal_id(), None, |transaction| {
            let receipt = transaction.authority.receipt(transaction.id, claim)?;
            if let Some(previous) = receipt.outcome {
                return if Settlement::from(previous) == outcome {
                    Ok(())
                } else {
                    Err(HandoffError::Invalid)
                };
            }
            if receipt.target.is_some() && outcome != Settlement::Failed {
                return Err(HandoffError::Invalid);
            }
            match transaction.authority(claim) {
                Ok(()) => (),
                Err(HandoffError::Deadline) if matches!(outcome, Settlement::Cutoff | Settlement::EngineStopped) => {
                    if transaction.now()? < claim.deadline() {
                        return Err(HandoffError::Deadline);
                    }
                }
                Err(error) => return Err(error),
            }
            transaction.current_mut(claim)?.outcome = Some(outcome.into());
            transaction.persist();
            Ok(())
        })
        .await
    }

    /// A claimed write: `step` runs only while `claim` is current, and the
    /// write is guarded on the same head the authority was read with.
    async fn claimed<T>(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        step: impl Fn(&Subjects, &View) -> Result<Step<T>, JournalStoreError>,
    ) -> Result<(T, Option<u64>), JournalStoreError> {
        let subjects = self.subjects(claim.journal_id());
        let (result, sequence) = self
            .guarded(&subjects, Needs::AUTHORITY, |view| {
                let mut transaction = self.transaction(claim.journal_id(), view);
                if let Err(refusal) = transaction.authority(claim) {
                    if !transaction.write {
                        return Err(fenced(refusal));
                    }
                    // An observed expiry is retained before it is refused.
                    return Ok(Step::Write {
                        subject: subjects.authority.clone(),
                        headers: record::headers(view.head.cursor, view.head.retry, None),
                        payload: self.encode(&transaction)?,
                        then: Err(JournalStoreError::Fenced),
                    });
                }
                if expected.epoch != claim.epoch() {
                    return Err(JournalStoreError::Fenced);
                }
                Ok(match step(&subjects, view)? {
                    Step::Done(value) => Step::Done(Ok(value)),
                    Step::Write {
                        subject,
                        headers,
                        payload,
                        then,
                    } => Step::Write {
                        subject,
                        headers,
                        payload,
                        then: Ok(then),
                    },
                })
            })
            .await?;
        Ok((result?, sequence))
    }
}

/// Authority refusals reach a claimed write as a fence; storage keeps its cause.
fn fenced(refusal: HandoffError) -> JournalStoreError {
    match refusal {
        HandoffError::Storage(error) => error,
        _ => JournalStoreError::Fenced,
    }
}

impl JetStreamJournalStore {
    /// Runs `operation` on the store's runtime and waits for it on this
    /// thread, refusing as unavailable if it does not answer within
    /// [`CHECK_TIMEOUT`]. A caller on a current-thread runtime that is also
    /// the store's cannot be answered, and is refused once the timeout passes.
    fn blocking<T, F>(
        &self,
        claim: &WorkerClaim,
        operation: fn(Arc<Inner>, WorkerClaim) -> F,
    ) -> Result<T, HandoffError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, HandoffError>> + Send + 'static,
    {
        let (sender, receiver) = mpsc::sync_channel(1);
        let task = operation(Arc::clone(&self.inner), claim.clone());
        self.runtime.spawn(async move {
            let _ = sender.send(task.await);
        });
        let wait = || {
            receiver
                .recv_timeout(CHECK_TIMEOUT)
                .unwrap_or(Err(JournalStoreError::Unavailable.into()))
        };
        // On a runtime worker, a task spawned from it waits in that worker's
        // own slot, which no other worker takes while this one blocks; hand
        // the worker's queue off first. A current-thread runtime cannot, and
        // refuses as unavailable once the timeout passes.
        match Handle::try_current() {
            Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(wait),
            _ => wait(),
        }
    }
}

#[async_trait]
impl HandoffStore for JetStreamJournalStore {
    async fn scope_status(&self, journal: &JournalId) -> Result<ScopeStatus, HandoffError> {
        let journal = journal.clone();
        self.run(move |inner| async move {
            inner
                .read(&journal, |transaction| Ok(transaction.authority.scope_status()))
                .await
        })
        .await
    }

    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        self.run(move |inner| async move {
            inner
                .transact(
                    request.source.journal_id(),
                    Some(LoadBounds::default()),
                    |transaction| transaction.prepare(&request),
                )
                .await
        })
        .await
    }

    async fn admit_worker_admission(&self, admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        let admission = admission.clone();
        self.run(move |inner| async move {
            inner
                .transact(
                    admission.request().source.journal_id(),
                    Some(LoadBounds::default()),
                    |transaction| transaction.admit(&admission),
                )
                .await
        })
        .await
    }

    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        let (journal, id) = (journal.clone(), id.clone());
        self.run(move |inner| async move {
            inner
                .read(&journal, |transaction| {
                    transaction
                        .authority
                        .admission(id.as_str())
                        .map(|record| record.status(transaction.id))
                        .transpose()
                })
                .await
        })
        .await
    }

    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.run(move |inner| async move {
            let id = request.journal_id.clone();
            inner
                .transact(&id, None, |transaction| {
                    transaction.claim(request.clone(), false, false)
                })
                .await
        })
        .await
    }

    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.run(move |inner| async move {
            let id = request.journal_id.clone();
            inner
                .transact(&id, None, |transaction| transaction.claim(request.clone(), true, false))
                .await
        })
        .await
    }

    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        let claim = claim.clone();
        self.run(move |inner| async move {
            inner
                .transact(claim.journal_id(), None, |transaction| {
                    transaction.authority(&claim)?;
                    if !claim.can_execute() {
                        return Err(HandoffError::RecoveryExhausted);
                    }
                    let current = transaction.current_mut(&claim)?;
                    if current.target.is_some() {
                        return Err(HandoffError::RecoveryRequired);
                    }
                    if current.started {
                        return Err(HandoffError::AlreadyRunning);
                    }
                    current.started = true;
                    transaction.persist();
                    Ok(())
                })
                .await
        })
        .await
    }

    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.blocking(
            claim,
            |inner, claim| async move { inner.check_current(&claim, true).await },
        )
    }

    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.blocking(
            claim,
            |inner, claim| async move { inner.check_current(&claim, false).await },
        )
    }

    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        let claim = claim.clone();
        self.run(move |inner| async move { inner.confirm(&claim, access, None).await.map(drop) })
            .await
    }

    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        let claim = claim.clone();
        self.run(move |inner| async move {
            let load = inner
                .confirm(&claim, access, Some(bounds))
                .await?
                .ok_or(JournalStoreError::Unavailable)?;
            if load.cursor.epoch != claim.epoch() {
                return Err(HandoffError::Fenced);
            }
            Ok(load)
        })
        .await
    }

    async fn revoked(&self, claim: &WorkerClaim) {
        // A claim already revoked answers on the first poll, as a local store's
        // does; only a current one waits for the record that revokes it.
        if !matches!(self.blocking(claim, Inner::is_revoked), Ok(false)) {
            return;
        }
        let claim = claim.clone();
        let _: Result<(), JournalStoreError> = self
            .run(move |inner| async move {
                inner.revoked(claim).await;
                Ok(())
            })
            .await;
    }

    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        let claim = claim.clone();
        self.run(move |inner| async move {
            inner
                .transact(claim.journal_id(), None, |transaction| {
                    if let Some(target) = &transaction.authority.receipt(transaction.id, &claim)?.target {
                        return Ok(target.into());
                    }
                    transaction.authority(&claim)?;
                    transaction.current_mut(&claim)?.target = Some(proposed.clone().into());
                    transaction.persist();
                    Ok(proposed.clone())
                })
                .await
        })
        .await
    }

    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        let claim = claim.clone();
        self.run(move |inner| async move {
            inner
                .read(claim.journal_id(), |transaction| {
                    Ok(transaction
                        .authority
                        .receipt(transaction.id, &claim)?
                        .target
                        .as_ref()
                        .map(RecoveryTarget::from))
                })
                .await
        })
        .await
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        let claim = claim.clone();
        self.run(move |inner| async move { inner.settle(&claim, outcome).await })
            .await
    }

    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        let claim = claim.clone();
        self.run(move |inner| async move {
            inner
                .read(claim.journal_id(), |transaction| {
                    Ok(transaction
                        .authority
                        .receipt(transaction.id, &claim)
                        .ok()
                        .and_then(|receipt| receipt.outcome)
                        .map(Settlement::from))
                })
                .await
        })
        .await
    }

    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        let (claim, event) = (claim.clone(), Bytes::copy_from_slice(event));
        self.run(move |inner| async move {
            let digest = ContentHash::of(&event);
            let (receipt, _) = inner
                .claimed(&claim, expected, |subjects, view| {
                    append_step(subjects, &view.head, expected, digest, &event)
                })
                .await?;
            Ok(receipt)
        })
        .await
    }

    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        let (claim, snapshot) = (claim.clone(), Bytes::copy_from_slice(snapshot));
        self.run(move |inner| async move {
            let ((), sequence) = inner
                .claimed(&claim, expected, |subjects, view| {
                    checkpoint_step(subjects, &view.head, expected, &snapshot)
                })
                .await?;
            inner.compact(&inner.subjects(claim.journal_id()), sequence).await;
            Ok(())
        })
        .await
    }
}

#[async_trait]
impl ScopeAdminStore for JetStreamJournalStore {
    async fn change_scope(
        &self,
        journal: &JournalId,
        change: ScopeChange,
    ) -> Result<ScopeChangeReceipt, ScopeAdminError> {
        let journal = journal.clone();
        self.run(move |inner| async move {
            inner
                .transact(&journal, None, |transaction| transaction.change_scope(change.clone()))
                .await
        })
        .await
    }
}
