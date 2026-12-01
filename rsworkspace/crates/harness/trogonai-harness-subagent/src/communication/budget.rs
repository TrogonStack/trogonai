//! What a record costs, measured in the bytes it will be written down as.
//!
//! Everything mutable is charged at its widest canonical shape, so a record
//! that is admitted now cannot stop fitting later just by making progress: a
//! timestamp that grows, a revision that grows, or a cursor that advances is
//! already paid for.

use trogonai_harness_permissions::SessionGrants;

use super::approval::Approval;
use super::canonical::{
    approval_charge, cursor_charge, delivery_wire_bytes, permission_grant_charge, retention_target_charge,
    work_notification_charge,
};
use super::cursor::{ConsumerCursor, RetentionTarget};
use super::delivery::Delivery;
use super::ledger::Ledger;
use super::work::WorkNotification;
use super::{
    MAX_ACTIVE_WORK_NOTIFICATION_BYTES, MAX_ACTIVE_WORK_NOTIFICATIONS, MAX_AUTHORITY_GRANT_BYTES, MAX_AUTHORITY_GRANTS,
    MAX_CONSUMER_CURSOR_BYTES, MAX_IRREDUCIBLE_CANONICAL_BYTES, MAX_LIVE_APPROVAL_BYTES, MAX_LIVE_APPROVALS,
    MAX_RETAINED_DELIVERY_CANONICAL_BYTES, MAX_RETENTION_TARGET_BYTES,
};

/// What everything a record cannot throw away costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CanonicalBudgetUsage {
    /// How many reporting timers are still running.
    pub active_work_count: usize,
    /// What those timers cost.
    pub active_work_bytes: usize,
    /// How many approvals could still authorize something.
    pub live_approval_count: usize,
    /// What those approvals cost.
    pub live_approval_bytes: usize,
    /// How many standing grants the tree root holds.
    pub authority_grant_count: usize,
    /// What those grants cost.
    pub authority_grant_bytes: usize,
    /// What the consumer cursors cost.
    pub consumer_cursor_bytes: usize,
    /// What the retention evidence costs.
    pub retention_target_bytes: usize,
    /// What all of it costs together.
    pub total_irreducible_bytes: usize,
}

impl CanonicalBudgetUsage {
    /// Whether every one of the nine limits still holds.
    fn within_limits(self) -> bool {
        self.active_work_count <= MAX_ACTIVE_WORK_NOTIFICATIONS
            && self.active_work_bytes <= MAX_ACTIVE_WORK_NOTIFICATION_BYTES
            && self.live_approval_count <= MAX_LIVE_APPROVALS
            && self.live_approval_bytes <= MAX_LIVE_APPROVAL_BYTES
            && self.authority_grant_count <= MAX_AUTHORITY_GRANTS
            && self.authority_grant_bytes <= MAX_AUTHORITY_GRANT_BYTES
            && self.consumer_cursor_bytes <= MAX_CONSUMER_CURSOR_BYTES
            && self.retention_target_bytes <= MAX_RETENTION_TARGET_BYTES
            && self.total_irreducible_bytes <= MAX_IRREDUCIBLE_CANONICAL_BYTES
    }

    /// This usage with one collection charged differently.
    fn with(mut self, collection: Collection, charge: CollectionCharge) -> Self {
        let old_bytes = match collection {
            Collection::Work => self.active_work_bytes,
            Collection::Approvals => self.live_approval_bytes,
            Collection::Grants => self.authority_grant_bytes,
            Collection::Cursors => self.consumer_cursor_bytes,
            Collection::Retention => self.retention_target_bytes,
        };
        self.total_irreducible_bytes = self
            .total_irreducible_bytes
            .saturating_sub(old_bytes)
            .saturating_add(charge.bytes);
        match collection {
            Collection::Work => {
                self.active_work_count = charge.count;
                self.active_work_bytes = charge.bytes;
            }
            Collection::Approvals => {
                self.live_approval_count = charge.count;
                self.live_approval_bytes = charge.bytes;
            }
            Collection::Grants => {
                self.authority_grant_count = charge.count;
                self.authority_grant_bytes = charge.bytes;
            }
            Collection::Cursors => self.consumer_cursor_bytes = charge.bytes,
            Collection::Retention => self.retention_target_bytes = charge.bytes,
        }
        self
    }
}

/// Which collection a replacement charge stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Collection {
    Work,
    Approvals,
    Grants,
    Cursors,
    Retention,
}

/// What one JSON array of things costs.
///
/// Starts at the two brackets, and every entry after the first brings the comma
/// in front of it along.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CollectionCharge {
    count: usize,
    bytes: usize,
}

impl Default for CollectionCharge {
    fn default() -> Self {
        Self { count: 0, bytes: 2 }
    }
}

impl CollectionCharge {
    fn add_bytes(&mut self, value_bytes: usize) {
        if self.count != 0 {
            self.bytes = self.bytes.saturating_add(1);
        }
        self.bytes = self.bytes.saturating_add(value_bytes);
        self.count = self.count.saturating_add(1);
    }
}

impl Ledger {
    /// What everything this record cannot throw away costs.
    #[must_use]
    pub fn canonical_budget_usage(&self) -> CanonicalBudgetUsage {
        let work = self.work_charge(None);
        let approvals = self.approval_charge(None);
        let grants = charge_grants(self.authority_grants());
        let cursors = self.cursor_charge(None);
        let retention = self.retention_charge(None);
        let total = work
            .bytes
            .saturating_add(approvals.bytes)
            .saturating_add(grants.bytes)
            .saturating_add(cursors.bytes)
            .saturating_add(retention.bytes);
        CanonicalBudgetUsage {
            active_work_count: work.count,
            active_work_bytes: work.bytes,
            live_approval_count: approvals.count,
            live_approval_bytes: approvals.bytes,
            authority_grant_count: grants.count,
            authority_grant_bytes: grants.bytes,
            consumer_cursor_bytes: cursors.bytes,
            retention_target_bytes: retention.bytes,
            total_irreducible_bytes: total,
        }
    }

    /// Whether this record is one the current capacity contract would admit.
    #[must_use]
    pub fn capacity_contract_satisfied(&self) -> bool {
        self.deliveries().iter().all(delivery_admission_fits) && self.canonical_budget_usage().within_limits()
    }

    /// Whether this timer would still leave the record inside its budget.
    ///
    /// A timer with the same work id is being replaced rather than added, so it
    /// is charged once, as the candidate.
    pub(super) fn work_admission_fits(&self, candidate: &WorkNotification) -> bool {
        let charge = self.work_charge(Some(candidate));
        self.canonical_budget_usage()
            .with(Collection::Work, charge)
            .within_limits()
    }

    /// Whether this approval would still leave the record inside its budget.
    pub(super) fn approval_admission_fits(&self, candidate: &Approval) -> bool {
        let charge = self.approval_charge(Some(candidate));
        self.canonical_budget_usage()
            .with(Collection::Approvals, charge)
            .within_limits()
    }

    /// Whether these grants would still leave the record inside its budget.
    pub(super) fn grant_admission_fits(&self, grants: &SessionGrants) -> bool {
        self.canonical_budget_usage()
            .with(Collection::Grants, charge_grants(grants))
            .within_limits()
    }

    /// Whether this cursor would still leave the record inside its budget.
    pub(super) fn cursor_admission_fits(&self, candidate: &ConsumerCursor) -> bool {
        let charge = self.cursor_charge(Some(candidate));
        self.canonical_budget_usage()
            .with(Collection::Cursors, charge)
            .within_limits()
    }

    /// Whether this retention evidence would still leave the record inside its
    /// budget.
    pub(super) fn retention_admission_fits(&self, candidate: &RetentionTarget) -> bool {
        let charge = self.retention_charge(Some(candidate));
        self.canonical_budget_usage()
            .with(Collection::Retention, charge)
            .within_limits()
    }

    fn work_charge(&self, candidate: Option<&WorkNotification>) -> CollectionCharge {
        let mut charge = CollectionCharge::default();
        for notification in self.work_notifications() {
            let replaced = candidate.is_some_and(|value| value.work_id == notification.work_id);
            if notification.stopped || replaced {
                continue;
            }
            charge.add_bytes(work_notification_charge(notification));
        }
        if let Some(candidate) = candidate {
            charge.add_bytes(work_notification_charge(candidate));
        }
        charge
    }

    fn approval_charge(&self, candidate: Option<&Approval>) -> CollectionCharge {
        let mut charge = CollectionCharge::default();
        for approval in self.approvals() {
            if approval.is_live() {
                charge.add_bytes(approval_charge(approval));
            }
        }
        if let Some(candidate) = candidate {
            charge.add_bytes(approval_charge(candidate));
        }
        charge
    }

    fn cursor_charge(&self, candidate: Option<&ConsumerCursor>) -> CollectionCharge {
        let mut charge = CollectionCharge::default();
        for cursor in self.cursors() {
            charge.add_bytes(cursor_charge(cursor));
        }
        if let Some(candidate) = candidate {
            charge.add_bytes(cursor_charge(candidate));
        }
        charge
    }

    fn retention_charge(&self, candidate: Option<&RetentionTarget>) -> CollectionCharge {
        let mut charge = CollectionCharge::default();
        for target in self.retention_targets() {
            charge.add_bytes(retention_target_charge(target));
        }
        if let Some(candidate) = candidate {
            charge.add_bytes(retention_target_charge(candidate));
        }
        charge
    }
}

fn charge_grants(grants: &SessionGrants) -> CollectionCharge {
    let mut charge = CollectionCharge::default();
    for grant in grants.grants() {
        charge.add_bytes(permission_grant_charge(grant));
    }
    charge
}

/// Whether one delivery is small enough to be retained.
pub(super) fn delivery_admission_fits(delivery: &Delivery) -> bool {
    delivery_wire_bytes(delivery) <= MAX_RETAINED_DELIVERY_CANONICAL_BYTES
}
