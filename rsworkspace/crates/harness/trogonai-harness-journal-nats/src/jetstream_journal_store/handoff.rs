//! Worker claims, settlements and scope policy on the journal's own stream.
//!
//! Every decision reads the head and the authority it names, decides on a
//! [`Transaction`], and publishes the new authority guarded on that head, so
//! a decision commits only against the state it read, and a claimed write
//! lands only while its claim is the one the authority names.

use std::future::Future;
use std::sync::mpsc;

use async_nats::jetstream::consumer::{DeliverPolicy, pull};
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

use super::{Inner, JetStreamJournalStore, Needs, Step, Subjects, View, append_step, checkpoint_step};
use crate::constants::{CHECK_TIMEOUT, MAX_ATTEMPTS, REREAD_BACKOFF};
use crate::record;
use trogonai_harness_host::handoff::authority::{Authority, ClaimKind, Transaction};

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
                self.authority_step(&subjects, view, &transaction, result)
            })
            .await?;
        result
    }

    fn transaction<'a>(&self, id: &'a JournalId, view: &'a View) -> Transaction<'a> {
        Transaction::new(
            id,
            Authority::clone(&view.authority),
            view.head.cursor,
            view.prefix.as_ref(),
            UnixMillis::from_system_time(self.clock.now()),
        )
    }

    /// Publishes the transaction's authority if it changed, answering `then`.
    fn authority_step<T>(
        &self,
        subjects: &Subjects,
        view: &View,
        transaction: &Transaction<'_>,
        then: T,
    ) -> Result<Step<T>, JournalStoreError> {
        if !transaction.changed() {
            return Ok(Step::Done(then));
        }
        let payload = serde_json::to_vec(transaction.authority()).map_err(|_| JournalStoreError::Invalid)?;
        if payload.len() > self.max_record_bytes {
            return Err(JournalStoreError::TooLarge);
        }
        let cursor = JournalCursor {
            epoch: transaction.epoch(),
            ..view.head.cursor
        };
        Ok(Step::Write {
            subject: subjects.authority.clone(),
            headers: record::headers(cursor, view.head.retry, None),
            payload: payload.into(),
            then,
        })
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
            transaction.confirm(claim, access)?;
            Ok(transaction.prefix().cloned())
        })
        .await
    }

    /// Waits until a successor, settlement, halt or scope change revokes
    /// `claim`. Only authority records change what revokes it, and every one
    /// after the head first read is delivered, so none lands unseen.
    async fn revoked(&self, claim: WorkerClaim) {
        let subjects = self.subjects(claim.journal_id());
        let mut moved = 0;
        loop {
            let view = match self.view(&subjects, Needs::AUTHORITY).await {
                Ok(Some(view)) => view,
                // A checkpoint purged the authority the head named; the next
                // read sees the head that replaced it. A journal that keeps
                // moving that fast is answered as revoked, as an unreadable one is.
                Ok(None) if moved < MAX_ATTEMPTS => {
                    moved += 1;
                    tokio::time::sleep(REREAD_BACKOFF).await;
                    continue;
                }
                Ok(None) | Err(_) => return,
            };
            moved = 0;
            if view
                .authority
                .revokes(claim.journal_id(), view.head.cursor.epoch, &claim)
            {
                return;
            }
            let Ok(consumer) = self
                .stream
                .create_consumer(pull::OrderedConfig {
                    filter_subject: subjects.authority.clone(),
                    deliver_policy: DeliverPolicy::ByStartSequence {
                        start_sequence: view.head.guard + 1,
                    },
                    ..Default::default()
                })
                .await
            else {
                return;
            };
            let Ok(mut records) = consumer.messages().await else {
                return;
            };
            // A record that cannot be read sends the loop back to a full read.
            while let Some(Ok(message)) = records.next().await {
                let decoded = message
                    .headers
                    .as_ref()
                    .map(record::cursor)
                    .and_then(Result::ok)
                    .zip(serde_json::from_slice::<Authority>(&message.payload).ok());
                let Some((cursor, authority)) = decoded else {
                    break;
                };
                if authority.revokes(claim.journal_id(), cursor.epoch, &claim) {
                    return;
                }
            }
        }
    }

    /// A claimed write: `step` runs only while `claim` is current, and the
    /// write is guarded on the same head the authority was read with.
    async fn claimed<T>(
        &self,
        claim: &WorkerClaim,
        step: impl Fn(&Subjects, &View) -> Result<Step<T>, JournalStoreError>,
    ) -> Result<(T, Option<u64>), JournalStoreError> {
        let subjects = self.subjects(claim.journal_id());
        let (result, sequence) = self
            .guarded(&subjects, Needs::AUTHORITY, |view| {
                let mut transaction = self.transaction(claim.journal_id(), view);
                match transaction.current(claim, ClaimAccess::Journal) {
                    Ok(()) => Ok(step(&subjects, view)?.map(Ok)),
                    // An observed expiry is retained before it is refused.
                    Err(refusal) => self.authority_step(&subjects, view, &transaction, Err(fenced(refusal))),
                }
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
    /// Runs `decide` against `id`'s authority on the store's runtime.
    fn decide<T, E, D>(
        &self,
        id: JournalId,
        prefix: Option<LoadBounds>,
        decide: D,
    ) -> impl Future<Output = Result<T, E>> + use<T, E, D>
    where
        T: Send + 'static,
        E: From<JournalStoreError> + Send + 'static,
        D: FnMut(&mut Transaction<'_>) -> Result<T, E> + Send + 'static,
    {
        self.run(move |inner| async move { inner.transact(&id, prefix, decide).await })
    }

    /// An authority check at an effect boundary, waited for on this thread
    /// and refused as unavailable if it does not answer within
    /// [`CHECK_TIMEOUT`]. A caller on a current-thread runtime that is also
    /// the store's cannot be answered, and is refused once the timeout passes.
    fn check_now(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let claim = claim.clone();
        let check = self.decide(claim.journal_id().clone(), None, move |transaction| {
            transaction.current(&claim, access)
        });
        self.runtime.spawn(async move {
            let _ = sender.send(check.await);
        });
        let wait = || {
            receiver
                .recv_timeout(CHECK_TIMEOUT)
                .unwrap_or(Err(JournalStoreError::Unavailable.into()))
        };
        // On a runtime worker, a task spawned from it waits in that worker's
        // own slot, which no other worker takes while this one blocks; hand
        // the worker's queue off first.
        match Handle::try_current() {
            Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(wait),
            _ => wait(),
        }
    }
}

#[async_trait]
impl HandoffStore for JetStreamJournalStore {
    async fn scope_status(&self, journal: &JournalId) -> Result<ScopeStatus, HandoffError> {
        self.decide(journal.clone(), None, |transaction| {
            Ok(transaction.authority().scope_status())
        })
        .await
    }

    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        let id = request.source.journal_id().clone();
        self.decide(id, Some(LoadBounds::default()), move |transaction| {
            transaction.prepare(&request)
        })
        .await
    }

    async fn admit_worker_admission(&self, admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        let admission = admission.clone();
        let id = admission.request().source.journal_id().clone();
        self.decide(id, Some(LoadBounds::default()), move |transaction| {
            transaction.admit(&admission)
        })
        .await
    }

    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        let (journal, id) = (journal.clone(), id.clone());
        self.decide(journal.clone(), None, move |transaction| {
            transaction.authority().worker_admission(&journal, &id)
        })
        .await
    }

    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        let id = request.journal_id.clone();
        self.decide(id, None, move |transaction| {
            transaction.claim(request.clone(), ClaimKind::Execution)
        })
        .await
    }

    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        let id = request.journal_id.clone();
        self.decide(id, None, move |transaction| {
            transaction.claim(request.clone(), ClaimKind::Terminal)
        })
        .await
    }

    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        let claim = claim.clone();
        self.decide(claim.journal_id().clone(), None, move |transaction| {
            transaction.start(&claim)
        })
        .await
    }

    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.check_now(claim, ClaimAccess::Execution)
    }

    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.check_now(claim, ClaimAccess::Journal)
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
        self.decide(claim.journal_id().clone(), None, move |transaction| {
            transaction.recovery_target(&claim, proposed.clone())
        })
        .await
    }

    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        let claim = claim.clone();
        self.decide(claim.journal_id().clone(), None, move |transaction| {
            transaction
                .authority()
                .bound_recovery_target(claim.journal_id(), &claim)
        })
        .await
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        let claim = claim.clone();
        self.decide(claim.journal_id().clone(), None, move |transaction| {
            transaction.settle(&claim, outcome)
        })
        .await
    }

    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        let claim = claim.clone();
        self.decide(claim.journal_id().clone(), None, move |transaction| {
            Ok(transaction.authority().settlement(claim.journal_id(), &claim))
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
                .claimed(&claim, |subjects, view| {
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
                .claimed(&claim, |subjects, view| {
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
        self.decide(journal.clone(), None, move |transaction| {
            transaction.change_scope(change.clone())
        })
        .await
    }
}
