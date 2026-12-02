//! A journal's worker authority, decided without I/O.
//!
//! Every [`HandoffStore`](crate::handoff::HandoffStore) keeps the same per-journal
//! state: its claims, settlements, recovery budget, terminal repairs and
//! halt, the authority clock's high-water, prepared admissions and scope
//! policy. A store reads one [`Authority`] with the journal's cursor under
//! its own per-journal transaction (a lock, a guarded write), runs one
//! decision on a [`Transaction`], and persists the result when
//! [`Transaction::changed`] says so. The rules live here once, so every
//! store applies the same ones.

mod records;

use serde::{Deserialize, Serialize};

use crate::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, MAX_RECEIPTS, MAX_TERMINAL_REPAIRS, MAX_WORKER_ADMISSIONS, RecoveryTarget,
    Settlement, WorkerAdmissionId, WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim,
    worker_admission_fingerprint,
};
use crate::journal::{JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalStoreError};
use crate::scope_lifecycle::{ScopeChange, ScopeChangeReceipt, ScopeLedger};
use crate::scope_status::{ScopeAdminError, ScopeDisposition, ScopeGeneration, ScopeStatus};
use records::{ClaimReceipt, Outcome, StoredAdmission, StoredRequest};
use trogonai_harness_types::UnixMillis;

/// Everything the host decides about one journal's workers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Authority {
    claims: Vec<ClaimReceipt>,
    budget: Budget,
    halt: HaltState,
    last_clock: Option<i64>,
    admissions: Vec<StoredAdmission>,
    scope: ScopeLedger,
}

/// Whether the journal may still be claimed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum HaltState {
    #[default]
    Running,
    /// Terminal repairs ran out, so no worker may hold the journal again.
    Halted,
}

/// What unresolved work has spent of its recovery and terminal repair allowance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Budget {
    recoveries: usize,
    recovery_limit: usize,
    terminal_repairs: usize,
}

impl Budget {
    /// The budget once a claim of `kind` allowing `limit` recoveries succeeds `previous`.
    fn spend(self, previous: Option<&ClaimReceipt>, limit: usize, kind: ClaimKind) -> Result<Self, HandoffError> {
        let (recoveries, recovery_limit) = if previous.is_some_and(ClaimReceipt::unresolved) {
            (self.recoveries.saturating_add(1), self.recovery_limit.min(limit))
        } else {
            (0, limit)
        };
        let exhausted = recoveries > recovery_limit;
        let terminal_repairs = match kind {
            ClaimKind::Execution if exhausted => return Err(HandoffError::RecoveryExhausted),
            ClaimKind::Execution => 0,
            ClaimKind::Terminal if !exhausted => return Err(HandoffError::Invalid),
            ClaimKind::Terminal if self.terminal_repairs >= MAX_TERMINAL_REPAIRS => {
                return Err(HandoffError::RecoveryExhausted);
            }
            ClaimKind::Terminal => self.terminal_repairs + 1,
        };
        Ok(Self {
            recoveries: recoveries.min(recovery_limit),
            recovery_limit,
            terminal_repairs,
        })
    }
}

/// Whether a claim may execute or only repair exhausted journal work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimKind {
    /// An ordinary claim, within the recovery budget.
    Execution,
    /// A terminal repair claim, once the budget is exhausted.
    Terminal,
}

impl Authority {
    /// The host's scope policy for the journal.
    #[must_use]
    pub fn scope_status(&self) -> ScopeStatus {
        self.scope.status()
    }

    /// Whether a successor, settlement, halt or scope change has revoked `claim`.
    #[must_use]
    pub fn revokes(&self, id: &JournalId, epoch: JournalEpoch, claim: &WorkerClaim) -> bool {
        matches!(
            self.owns(id, epoch, claim),
            Err(HandoffError::Fenced | HandoffError::RecoveryExhausted)
        )
    }

    /// The settlement of exactly `claim`, readable after expiry or takeover.
    #[must_use]
    pub fn settlement(&self, id: &JournalId, claim: &WorkerClaim) -> Option<Settlement> {
        self.receipt(id, claim)
            .ok()
            .and_then(|receipt| receipt.outcome)
            .map(Settlement::from)
    }

    /// The repair target bound to exactly `claim`, readable after takeover.
    pub fn bound_recovery_target(
        &self,
        id: &JournalId,
        claim: &WorkerClaim,
    ) -> Result<Option<RecoveryTarget>, HandoffError> {
        Ok(self.receipt(id, claim)?.target.as_ref().map(RecoveryTarget::from))
    }

    /// The retained evidence of admission `admission`, if any.
    pub fn worker_admission(
        &self,
        id: &JournalId,
        admission: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        self.admission(admission.as_str())
            .map(|record| record.status(id))
            .transpose()
    }

    /// Refuses an authority no sequence of decisions could have produced for
    /// a journal at `cursor`, such as one read back corrupted or tampered.
    pub fn validate(&self, id: &JournalId, cursor: JournalCursor) -> Result<(), JournalStoreError> {
        let invalid = || JournalStoreError::Invalid;
        if self.claims.len() > MAX_RECEIPTS || self.admissions.len() > MAX_WORKER_ADMISSIONS {
            return Err(invalid());
        }
        self.scope.validate_journal(id).map_err(|_| invalid())?;
        let scope = self.scope.status();
        let mut workers = std::collections::BTreeSet::new();
        let mut previous: Option<&ClaimReceipt> = None;
        let mut budget = Budget::default();
        let mut previous_generation = ScopeGeneration::initial();
        for receipt in &self.claims {
            let generation = receipt.scope_generation;
            let inherited = previous.and_then(ClaimReceipt::inherited_target);
            receipt.claim(id).map_err(|_| invalid())?;
            if !self.scope.was_active(generation)
                || generation > scope.generation
                || generation < previous_generation
                || !workers.insert(receipt.request.worker.as_str())
                || receipt.request.predecessor != previous.map(|previous| previous.epoch)
                || receipt.epoch
                    != previous
                        .map_or(JournalCursor::INITIAL.epoch, |previous| previous.epoch)
                        .successor()?
                || ((!receipt.execution || receipt.target.is_some())
                    && receipt.outcome.is_some_and(|outcome| outcome != Outcome::Failed))
                || inherited.is_some_and(|target| receipt.target.as_ref() != Some(target))
            {
                return Err(invalid());
            }
            let kind = if receipt.execution {
                ClaimKind::Execution
            } else {
                ClaimKind::Terminal
            };
            budget = budget
                .spend(previous, receipt.request.recovery_limit, kind)
                .map_err(|_| invalid())?;
            previous_generation = generation;
            previous = Some(receipt);
        }
        if self.budget != budget {
            return Err(invalid());
        }
        let epoch = previous.map_or(JournalCursor::INITIAL.epoch, |receipt| receipt.epoch);
        let expected = match self.halt {
            HaltState::Running => epoch,
            // Only a terminal claim refused for want of repairs halts a journal.
            HaltState::Halted
                if budget.spend(previous, budget.recovery_limit, ClaimKind::Terminal)
                    == Err(HandoffError::RecoveryExhausted) =>
            {
                epoch.successor()?
            }
            HaltState::Halted => return Err(invalid()),
        };
        if cursor.epoch != expected || (previous.is_some() && self.last_clock.is_none()) {
            return Err(invalid());
        }
        let mut identities = std::collections::BTreeSet::new();
        let mut destinations = std::collections::BTreeSet::new();
        for record in &self.admissions {
            let admission = record.receipt(id).map_err(|_| invalid())?;
            let request = admission.request();
            let source = self.receipt(id, &request.source).map_err(|_| invalid())?;
            if !identities.insert(record.id.as_str())
                || !destinations.insert(record.destination.worker.as_str())
                || request.expected.epoch != request.source.epoch()
                || request.expected.sequence > cursor.sequence
                || request.destination.predecessor != Some(request.source.epoch())
                || request.destination.worker == *request.source.worker()
                || (record.admitted.is_none()
                    && self
                        .claims
                        .iter()
                        .any(|claim| claim.request.worker == request.destination.worker.as_str()))
            {
                return Err(invalid());
            }
            let Some(epoch) = record.admitted else {
                continue;
            };
            let destination = self
                .receipt(id, &WorkerClaim::confirmed(request.destination.clone(), epoch))
                .map_err(|_| invalid())?;
            // Admission takes over a source that could still execute, in its
            // own scope generation.
            if epoch != request.source.epoch().successor()?
                || destination.scope_generation != source.scope_generation
                || source.outcome.is_some()
                || source.target.is_some()
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    /// The receipt of exactly `claim`, current or not.
    fn receipt(&self, id: &JournalId, claim: &WorkerClaim) -> Result<&ClaimReceipt, HandoffError> {
        self.claims
            .iter()
            .find(|receipt| receipt.epoch == claim.epoch())
            .filter(|receipt| receipt.claim(id).as_ref() == Ok(claim))
            .ok_or(HandoffError::Fenced)
    }

    /// Whether `claim` is the journal's current, unsettled claim.
    fn owns(&self, id: &JournalId, epoch: JournalEpoch, claim: &WorkerClaim) -> Result<(), HandoffError> {
        let scope = self.scope_status();
        if scope.disposition != ScopeDisposition::Active {
            return Err(HandoffError::Fenced);
        }
        if self.halt == HaltState::Halted {
            return Err(HandoffError::RecoveryExhausted);
        }
        let current = self.claims.last().ok_or(HandoffError::Fenced)?;
        if current.scope_generation != scope.generation {
            return Err(HandoffError::Fenced);
        }
        if current.claim(id)? != *claim || current.outcome.is_some() || epoch != claim.epoch() {
            return Err(HandoffError::Fenced);
        }
        Ok(())
    }

    fn admission(&self, id: &str) -> Option<&StoredAdmission> {
        self.admissions.iter().find(|record| record.id == id)
    }
}

/// Whether a claim acquires a prepared admission or an ordinary one; only
/// the former may take a destination a preparation reserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Admission {
    Ordinary,
    Prepared,
}

/// One decision against the authority and cursor a store read together.
#[derive(Debug)]
pub struct Transaction<'a> {
    id: &'a JournalId,
    authority: Authority,
    epoch: JournalEpoch,
    cursor: JournalCursor,
    prefix: Option<&'a JournalLoad>,
    sampled: Option<UnixMillis>,
    read_clock: Option<i64>,
    write: bool,
}

impl<'a> Transaction<'a> {
    /// Starts a decision on `authority` for the journal at `cursor`. `now`
    /// is the host authority clock, sampled once for the whole decision; an
    /// unrepresentable time refuses every deadline. `prefix` is the complete
    /// acknowledged snapshot and tail, which only admissions read.
    #[must_use]
    pub fn new(
        id: &'a JournalId,
        authority: Authority,
        cursor: JournalCursor,
        prefix: Option<&'a JournalLoad>,
        now: Option<UnixMillis>,
    ) -> Self {
        Self {
            id,
            read_clock: authority.last_clock,
            authority,
            epoch: cursor.epoch,
            cursor,
            prefix,
            sampled: now,
            write: false,
        }
    }

    /// Raises the clock high-water to `floor` before deciding, for a store
    /// that sampled the clock before waiting for its transaction: a higher
    /// durable clock written meanwhile is not a rollback, but a live clock
    /// behind the earlier sample is.
    pub fn raise_clock_floor(&mut self, floor: UnixMillis) {
        let floor = floor.as_millis();
        self.authority.last_clock = Some(self.authority.last_clock.map_or(floor, |clock| clock.max(floor)));
    }

    /// Whether the decision changed state the store must persist, including
    /// a refusal that must be durable before it is answered.
    #[must_use]
    pub const fn changed(&self) -> bool {
        self.write
    }

    /// Marks the decision as one to persist even though no rule required it.
    pub fn persist(&mut self) {
        self.write = true;
    }

    /// The authority as the decision left it.
    #[must_use]
    pub const fn authority(&self) -> &Authority {
        &self.authority
    }

    /// The complete prefix the decision was given, if any.
    #[must_use]
    pub const fn prefix(&self) -> Option<&'a JournalLoad> {
        self.prefix
    }

    /// The journal's writer epoch as the decision left it; a claim or a halt
    /// advances it.
    #[must_use]
    pub const fn epoch(&self) -> JournalEpoch {
        self.epoch
    }

    /// The authority and epoch to persist, and whether to.
    #[must_use]
    pub fn into_parts(self) -> (Authority, JournalEpoch, bool) {
        (self.authority, self.epoch, self.write)
    }

    /// Current authority for `claim`, persisting an observed expiry.
    fn authorize(&mut self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.authority.owns(self.id, self.epoch, claim)?;
        if self.now()? >= claim.deadline() {
            self.persist();
            return Err(HandoffError::Deadline);
        }
        Ok(())
    }

    /// Current authority for `claim` at an effect boundary, with the
    /// execution-only refusals when `access` is [`ClaimAccess::Execution`].
    pub fn current(&mut self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        self.authorize(claim)?;
        if access == ClaimAccess::Execution {
            self.execution(claim)?;
        }
        Ok(())
    }

    /// [`current`](Self::current), retaining the clock's high-water when it
    /// moved: before success, and before an observed expiry or rollback.
    pub fn confirm(&mut self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        let current = self.current(claim, access);
        if matches!(current, Ok(()) | Err(HandoffError::Deadline)) && self.clock_moved() {
            self.persist();
        }
        current
    }

    /// Whether the clock high-water differs from the one the decision read,
    /// as a sample or a raised floor makes it.
    fn clock_moved(&self) -> bool {
        self.authority.last_clock != self.read_clock
    }

    /// Acquires `request`, or returns its original claim on an exact retry.
    pub fn claim(&mut self, request: ClaimRequest, kind: ClaimKind) -> Result<WorkerClaim, HandoffError> {
        self.claim_in(request, kind, Admission::Ordinary)
    }

    /// Admits execution once for `claim`.
    pub fn start(&mut self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.current(claim, ClaimAccess::Execution)?;
        let current = self.current_mut()?;
        if current.started {
            return Err(HandoffError::AlreadyRunning);
        }
        current.started = true;
        self.persist();
        Ok(())
    }

    /// Settles `claim`, or accepts an exact retry of its settlement.
    pub fn settle(&mut self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        if !claim.can_execute() && outcome != Settlement::Failed {
            return Err(HandoffError::Invalid);
        }
        let receipt = self.authority.receipt(self.id, claim)?;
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
        match self.authorize(claim) {
            Ok(()) => (),
            // A worker cut off by its deadline may still record why it stopped,
            // unless the clock rolled back behind the high-water.
            Err(HandoffError::Deadline) if matches!(outcome, Settlement::Cutoff | Settlement::EngineStopped) => {
                self.now()?;
            }
            Err(error) => return Err(error),
        }
        self.current_mut()?.outcome = Some(outcome.into());
        self.persist();
        Ok(())
    }

    /// Binds `proposed` as `claim`'s repair target, or returns the one bound.
    pub fn recovery_target(
        &mut self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        if let Some(target) = &self.authority.receipt(self.id, claim)?.target {
            return Ok(target.into());
        }
        self.authorize(claim)?;
        self.current_mut()?.target = Some(proposed.clone().into());
        self.persist();
        Ok(proposed)
    }

    /// Prepares an admission, or returns the retained one on an exact retry.
    pub fn prepare(&mut self, request: &WorkerAdmissionRequest) -> Result<WorkerAdmissionReceipt, HandoffError> {
        if let Some(record) = self.authority.admission(request.id.as_str()) {
            let receipt = record.receipt(self.id)?;
            if receipt.request() != request {
                return Err(HandoffError::AdmissionConflict);
            }
            return Ok(receipt);
        }
        self.check_admission(request, HandoffError::Fenced)?;
        if self
            .authority
            .admissions
            .iter()
            .any(|record| record.destination.worker == request.destination.worker.as_str())
        {
            return Err(HandoffError::AdmissionConflict);
        }
        if self.authority.admissions.len() >= MAX_WORKER_ADMISSIONS {
            return Err(JournalStoreError::TooLarge.into());
        }
        let source = self.authority.receipt(self.id, &request.source)?.request.clone();
        self.authority
            .admissions
            .push(StoredAdmission::prepared(request, source));
        self.persist();
        Ok(WorkerAdmissionReceipt::confirmed(request.clone()))
    }

    /// Admits a prepared destination claim, or returns it on an exact retry.
    pub fn admit(&mut self, admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        let request = admission.request();
        let index = self
            .authority
            .admissions
            .iter()
            .position(|record| record.id == request.id.as_str())
            .ok_or(HandoffError::AdmissionConflict)?;
        let record = &self.authority.admissions[index];
        if record.receipt(self.id)? != *admission {
            return Err(HandoffError::AdmissionConflict);
        }
        if let Some(epoch) = record.admitted {
            return Ok(WorkerClaim::confirmed(request.destination.clone(), epoch));
        }
        self.check_admission(request, HandoffError::AdmissionConflict)?;
        let claim = self.claim_in(request.destination.clone(), ClaimKind::Execution, Admission::Prepared)?;
        self.authority.admissions[index].admitted = Some(claim.epoch());
        Ok(claim)
    }

    /// Applies a scope change, or returns its retained receipt on an exact retry.
    pub fn change_scope(&mut self, change: ScopeChange) -> Result<ScopeChangeReceipt, ScopeAdminError> {
        let prior = self.authority.scope.status();
        let receipt = self.authority.scope.change(self.id, change)?;
        if self.authority.scope.status() != prior {
            self.persist();
        }
        Ok(receipt)
    }

    /// The host clock, refused if it is behind the durable high-water.
    fn now(&mut self) -> Result<UnixMillis, HandoffError> {
        let now = self.sampled.ok_or(HandoffError::Deadline)?;
        if self
            .authority
            .last_clock
            .is_some_and(|previous| now.as_millis() < previous)
        {
            return Err(HandoffError::Deadline);
        }
        self.authority.last_clock = Some(now.as_millis());
        Ok(now)
    }

    fn execution(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        if !claim.can_execute() {
            return Err(HandoffError::RecoveryExhausted);
        }
        if self
            .authority
            .claims
            .last()
            .is_some_and(|receipt| receipt.target.is_some())
        {
            return Err(HandoffError::RecoveryRequired);
        }
        Ok(())
    }

    /// The current receipt, once a check has proved it is the caller's.
    fn current_mut(&mut self) -> Result<&mut ClaimReceipt, HandoffError> {
        self.authority.claims.last_mut().ok_or(HandoffError::Fenced)
    }

    fn claim_in(
        &mut self,
        request: ClaimRequest,
        kind: ClaimKind,
        admission: Admission,
    ) -> Result<WorkerClaim, HandoffError> {
        if request.journal_id != *self.id {
            return Err(HandoffError::Invalid);
        }
        let terminal = kind == ClaimKind::Terminal;
        let scope = self.authority.scope_status();
        if scope.disposition != ScopeDisposition::Active {
            return Err(HandoffError::Fenced);
        }
        if let Some(receipt) = self
            .authority
            .claims
            .iter()
            .find(|receipt| receipt.request.worker == request.worker.as_str())
        {
            if receipt.request.request(self.id)? != request {
                return Err(HandoffError::Invalid);
            }
            if receipt.execution == terminal {
                return Err(if terminal {
                    HandoffError::Invalid
                } else {
                    HandoffError::RecoveryExhausted
                });
            }
            if receipt.scope_generation != scope.generation {
                return Err(HandoffError::Fenced);
            }
            return receipt.claim(self.id);
        }
        if admission == Admission::Ordinary
            && self
                .authority
                .admissions
                .iter()
                .any(|record| record.admitted.is_none() && record.destination.worker == request.worker.as_str())
        {
            return Err(HandoffError::AdmissionRequired);
        }
        if self.now()? >= request.deadline {
            self.persist();
            return Err(HandoffError::Invalid);
        }
        if self.authority.halt == HaltState::Halted {
            return Err(HandoffError::RecoveryExhausted);
        }
        let previous = self.authority.claims.last();
        if previous.map(|receipt| receipt.epoch) != request.predecessor
            || previous.is_some_and(|receipt| receipt.epoch != self.epoch)
        {
            return Err(HandoffError::Fenced);
        }
        let budget = match self
            .authority
            .budget
            .spend(previous, request.recovery_limit.get(), kind)
        {
            Err(HandoffError::RecoveryExhausted) if terminal => {
                self.epoch = self.epoch.successor()?;
                self.authority.halt = HaltState::Halted;
                self.persist();
                return Err(HandoffError::RecoveryExhausted);
            }
            spent => spent?,
        };
        if self.authority.claims.len() >= MAX_RECEIPTS {
            return Err(JournalStoreError::TooLarge.into());
        }
        let target = previous.and_then(ClaimReceipt::inherited_target).cloned();
        let epoch = self.epoch.successor()?;
        let receipt = ClaimReceipt {
            scope_generation: scope.generation,
            request: StoredRequest::from(&request),
            epoch,
            execution: !terminal,
            started: false,
            outcome: None,
            target,
        };
        let claim = receipt.claim(self.id)?;
        self.epoch = epoch;
        self.authority.budget = budget;
        self.authority.claims.push(receipt);
        self.persist();
        Ok(claim)
    }

    /// Checks a worker admission against current source authority and the
    /// actual prefix.
    fn check_admission(
        &mut self,
        request: &WorkerAdmissionRequest,
        prefix_error: HandoffError,
    ) -> Result<(), HandoffError> {
        self.authority.owns(self.id, self.epoch, &request.source)?;
        self.execution(&request.source)?;
        if request.destination.journal_id != *self.id
            || request.destination.predecessor != Some(request.source.epoch())
            || request.destination.worker == *request.source.worker()
        {
            return Err(HandoffError::AdmissionConflict);
        }
        if request.expected != self.cursor || request.expected.epoch != request.source.epoch() {
            return Err(prefix_error);
        }
        let prefix = self.prefix.ok_or(JournalStoreError::Unavailable)?;
        if worker_admission_fingerprint(prefix) != request.prefix_fingerprint {
            return Err(HandoffError::AdmissionConflict);
        }
        if self
            .authority
            .claims
            .iter()
            .any(|claim| claim.request.worker == request.destination.worker.as_str())
        {
            return Err(HandoffError::AdmissionConflict);
        }
        let now = self.now()?;
        if now >= request.source.deadline() || now >= request.destination.deadline {
            self.persist();
            return Err(HandoffError::Deadline);
        }
        // A reservation its own destination claim could not be granted would
        // only block that worker.
        self.authority.budget.spend(
            self.authority.claims.last(),
            request.destination.recovery_limit.get(),
            ClaimKind::Execution,
        )?;
        if self.authority.claims.len() >= MAX_RECEIPTS {
            return Err(JournalStoreError::TooLarge.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
