use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::pending_attempt_quota::PendingAttemptQuota;
use super::prewarm_usage::PrewarmUsage;
use super::quota_limits::QuotaLimits;
use super::snapshot_usage::SnapshotUsage;
use crate::constants::{
    MAX_REFUND_RECEIPT_BYTES, MAX_REFUND_RECEIPTS, REFUND_RECEIPT_OVERHEAD_BYTES, REFUND_RECEIPT_RETENTION,
};

/// A tenant's usage for one month. Carries no caps: every check reads them from the broker's configuration
/// ([`QuotaLimits`]), so a configuration change applies mid-month and a new month's record cannot pick up stale caps.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuotaRecord {
    pub cpu_seconds_used: u32,
    pub wall_seconds_used: u32,
    /// Snapshot usage recorded before snapshot accounting moved to its own store. Read only to carry it over.
    #[serde(default)]
    pub snapshot: SnapshotUsage,
    #[serde(default)]
    pub active_leases: u32,
    #[serde(default)]
    pub prewarm: PrewarmUsage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_attempt: Option<PendingAttemptQuota>,
    /// Releases already refunded to this record, by lease id, with the Unix
    /// second the refund was applied. Lives in the record so the receipt and
    /// the refund commit in one compare-and-swap: a refund repeated after a
    /// crash, a redelivery or a second broker finds its receipt and does
    /// nothing. Receipts older than [`REFUND_RECEIPT_RETENTION`] are dropped
    /// when the record is next written.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub refunded_releases: BTreeMap<String, u64>,
}

impl QuotaRecord {
    pub fn would_exceed(&self, cpu_seconds: u32, wall_seconds: u32, limits: &QuotaLimits) -> bool {
        self.cpu_seconds_used.saturating_add(cpu_seconds) > limits.cpu
            || self.wall_seconds_used.saturating_add(wall_seconds) > limits.wall
    }

    pub fn consume(&mut self, cpu_seconds: u32, wall_seconds: u32) {
        self.cpu_seconds_used = self.cpu_seconds_used.saturating_add(cpu_seconds);
        self.wall_seconds_used = self.wall_seconds_used.saturating_add(wall_seconds);
    }

    pub fn release(&mut self, cpu_seconds: u32, wall_seconds: u32) {
        self.cpu_seconds_used = self.cpu_seconds_used.saturating_sub(cpu_seconds);
        self.wall_seconds_used = self.wall_seconds_used.saturating_sub(wall_seconds);
    }

    /// Returns a released lease's quota and its active slot, once per
    /// `release_id`. False, with nothing changed, when this record already
    /// holds the receipt. `now` is Unix seconds.
    pub fn refund_release_once(&mut self, release_id: &str, now: u64, cpu_seconds: u32, wall_seconds: u32) -> bool {
        let keep = REFUND_RECEIPT_RETENTION.as_secs();
        self.refunded_releases.retain(|_, at| now.saturating_sub(*at) < keep);
        if self.refunded_releases.contains_key(release_id) {
            return false;
        }
        self.release(cpu_seconds, wall_seconds);
        self.decrement_active_leases();
        self.refunded_releases.insert(release_id.to_string(), now);
        let mut bytes: usize = self
            .refunded_releases
            .keys()
            .map(|id| id.len() + REFUND_RECEIPT_OVERHEAD_BYTES)
            .sum();
        while self.refunded_releases.len() > MAX_REFUND_RECEIPTS || bytes > MAX_REFUND_RECEIPT_BYTES {
            let Some(oldest) = self
                .refunded_releases
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            bytes -= oldest.len() + REFUND_RECEIPT_OVERHEAD_BYTES;
            self.refunded_releases.remove(&oldest);
        }
        true
    }

    pub fn active_lease_count(&self) -> u32 {
        self.active_leases
    }

    pub fn at_active_lease_cap(&self, limits: &QuotaLimits) -> bool {
        self.active_leases >= limits.active
    }

    pub fn increment_active_leases(&mut self) {
        self.active_leases = self.active_leases.saturating_add(1);
    }

    pub fn decrement_active_leases(&mut self) {
        self.active_leases = self.active_leases.saturating_sub(1);
    }
}

pub(super) fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
