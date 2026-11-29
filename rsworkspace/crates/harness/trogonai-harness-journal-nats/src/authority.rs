//! A journal's worker authority: its claims, settlements, recovery budget,
//! admissions and scope policy, decided without I/O.
//!
//! The rules mirror the native durable store's, so both stores pass the same
//! contract suites. The store reads one [`Authority`] with the journal head,
//! runs a decision on a [`Transaction`], and publishes the result guarded on
//! that head, so every decision commits only against the state it read.

mod records;

use serde::{Deserialize, Serialize};
use trogonai_harness_host::handoff::{
    ClaimRequest, HandoffError, MAX_TERMINAL_REPAIRS, MAX_WORKER_ADMISSIONS, WorkerAdmissionReceipt,
    WorkerAdmissionRequest, WorkerClaim, worker_admission_fingerprint,
};
use trogonai_harness_host::journal::{JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalStoreError};
use trogonai_harness_host::scope_lifecycle::{
    ScopeAdminError, ScopeChange, ScopeChangeReceipt, ScopeDisposition, ScopeLedger, ScopeStatus,
};
use trogonai_harness_types::UnixMillis;

pub(crate) use records::{ClaimReceipt, Outcome, StoredAdmission, StoredRequest};

use crate::constants::MAX_RECEIPTS;

/// Everything the host decides about a journal's workers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Authority {
    pub(crate) claims: Vec<ClaimReceipt>,
    pub(crate) recoveries: usize,
    pub(crate) recovery_limit: usize,
    pub(crate) terminal_repairs: usize,
    pub(crate) halted: bool,
    pub(crate) last_clock: Option<i64>,
    pub(crate) admissions: Vec<StoredAdmission>,
    pub(crate) scope: ScopeLedger,
}

/// One decision against the authority and head it read.
pub(crate) struct Transaction<'a> {
    pub(crate) id: &'a JournalId,
    pub(crate) authority: Authority,
    /// The journal's writer epoch; a claim advances it.
    pub(crate) epoch: JournalEpoch,
    /// The journal's durable cursor as the head states it.
    pub(crate) cursor: JournalCursor,
    /// The complete acknowledged prefix, for decisions that fingerprint it.
    pub(crate) prefix: Option<&'a JournalLoad>,
    /// The host clock, sampled once for the whole decision.
    pub(crate) sampled: Option<UnixMillis>,
    /// Whether the decision changed state that must be published.
    pub(crate) write: bool,
}

impl Authority {
    pub(crate) fn scope_status(&self) -> ScopeStatus {
        self.scope.status()
    }

    /// The receipt of exactly `claim`, current or not.
    pub(crate) fn receipt(&self, id: &JournalId, claim: &WorkerClaim) -> Result<&ClaimReceipt, HandoffError> {
        self.claims
            .iter()
            .find(|receipt| receipt.epoch == claim.epoch())
            .filter(|receipt| receipt.claim(id).as_ref() == Ok(claim))
            .ok_or(HandoffError::Fenced)
    }

    /// Whether `claim` is the journal's current, unsettled claim.
    pub(crate) fn owns(&self, id: &JournalId, epoch: JournalEpoch, claim: &WorkerClaim) -> Result<(), HandoffError> {
        let scope = self.scope_status();
        if scope.disposition != ScopeDisposition::Active {
            return Err(HandoffError::Fenced);
        }
        if self.halted {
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

    /// Whether a successor, settlement, halt or scope change has revoked `claim`.
    pub(crate) fn revokes(&self, id: &JournalId, epoch: JournalEpoch, claim: &WorkerClaim) -> bool {
        matches!(
            self.owns(id, epoch, claim),
            Err(HandoffError::Fenced | HandoffError::RecoveryExhausted)
        )
    }

    pub(crate) fn admission(&self, id: &str) -> Option<&StoredAdmission> {
        self.admissions.iter().find(|record| record.id == id)
    }
}

impl Transaction<'_> {
    /// Marks the decision as one to publish.
    pub(crate) fn persist(&mut self) {
        self.write = true;
    }

    /// The host clock, refused if it is behind the durable high-water.
    pub(crate) fn now(&mut self) -> Result<UnixMillis, HandoffError> {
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

    /// Current authority for `claim`, persisting an observed expiry.
    pub(crate) fn authority(&mut self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.authority.owns(self.id, self.epoch, claim)?;
        if self.now()? >= claim.deadline() {
            self.persist();
            return Err(HandoffError::Deadline);
        }
        Ok(())
    }

    /// Current authority for `claim` at an effect boundary, with the
    /// execution-only refusals when `execution`.
    pub(crate) fn current(&mut self, claim: &WorkerClaim, execution: bool) -> Result<(), HandoffError> {
        self.authority(claim)?;
        if execution {
            self.execution(claim)?;
        }
        Ok(())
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

    /// Acquires or retries a claim, mirroring the native store's `claim_in`.
    pub(crate) fn claim(
        &mut self,
        request: ClaimRequest,
        terminal: bool,
        admission: bool,
    ) -> Result<WorkerClaim, HandoffError> {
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
        if !admission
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
        if self.authority.halted {
            return Err(HandoffError::RecoveryExhausted);
        }
        let previous = self.authority.claims.last();
        if previous.map(|receipt| receipt.epoch) != request.predecessor
            || previous.is_some_and(|receipt| receipt.epoch != self.epoch)
        {
            return Err(HandoffError::Fenced);
        }
        let unresolved =
            previous.is_some_and(|receipt| !matches!(receipt.outcome, Some(Outcome::Completed | Outcome::Failed)));
        let (recoveries, recovery_limit) = if unresolved {
            (
                self.authority
                    .recoveries
                    .checked_add(1)
                    .ok_or(HandoffError::RecoveryExhausted)?,
                self.authority.recovery_limit.min(request.recovery_limit.get()),
            )
        } else {
            (0, request.recovery_limit.get())
        };
        if terminal && recoveries <= recovery_limit {
            return Err(HandoffError::Invalid);
        }
        if !terminal && recoveries > recovery_limit {
            return Err(HandoffError::RecoveryExhausted);
        }
        if terminal && self.authority.terminal_repairs >= MAX_TERMINAL_REPAIRS {
            self.epoch = self.epoch.successor()?;
            self.authority.halted = true;
            self.persist();
            return Err(HandoffError::RecoveryExhausted);
        }
        if self.authority.claims.len() >= MAX_RECEIPTS {
            return Err(JournalStoreError::TooLarge.into());
        }
        let target = previous
            .filter(|_| unresolved)
            .and_then(|receipt| receipt.target.clone());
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
        self.authority.recoveries = recoveries.min(recovery_limit);
        self.authority.recovery_limit = recovery_limit;
        self.authority.terminal_repairs = if terminal {
            self.authority.terminal_repairs + 1
        } else {
            0
        };
        self.authority.claims.push(receipt);
        self.persist();
        Ok(claim)
    }

    /// Checks a worker admission against current source authority and the
    /// actual prefix, mirroring the native store's `check_admission`.
    pub(crate) fn check_admission(
        &mut self,
        request: &WorkerAdmissionRequest,
        prefix_error: HandoffError,
    ) -> Result<(), HandoffError> {
        self.authority.owns(self.id, self.epoch, &request.source)?;
        if !request.source.can_execute() {
            return Err(HandoffError::RecoveryExhausted);
        }
        if self.authority.claims.last().is_some_and(|claim| claim.target.is_some()) {
            return Err(HandoffError::RecoveryRequired);
        }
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
        Ok(())
    }

    /// Prepares an admission, or returns the retained one on an exact retry.
    pub(crate) fn prepare(&mut self, request: &WorkerAdmissionRequest) -> Result<WorkerAdmissionReceipt, HandoffError> {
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
    pub(crate) fn admit(&mut self, admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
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
        let claim = self.claim(request.destination.clone(), false, true)?;
        self.authority.admissions[index].admitted = Some(claim.epoch());
        Ok(claim)
    }

    /// Applies a scope change, or returns its retained receipt on an exact retry.
    pub(crate) fn change_scope(&mut self, change: ScopeChange) -> Result<ScopeChangeReceipt, ScopeAdminError> {
        let prior = self.authority.scope.status();
        let receipt = self.authority.scope.change(self.id, change)?;
        if self.authority.scope.status() != prior {
            self.persist();
        }
        Ok(receipt)
    }

    /// The current receipt, after checking it is exactly `claim`.
    pub(crate) fn current_mut(&mut self, claim: &WorkerClaim) -> Result<&mut ClaimReceipt, HandoffError> {
        self.authority.receipt(self.id, claim)?;
        self.authority.claims.last_mut().ok_or(HandoffError::Fenced)
    }
}

#[cfg(test)]
mod tests;
