use std::num::NonZeroU64;

/// Maximum durable events for one work stream. Writes that would exceed it fail.
pub const WORK_HISTORY_LIMIT: NonZeroU64 = NonZeroU64::MIN.saturating_add(16_383);

/// Claim fences a private assignment may reach before retries are exhausted.
///
/// The host closes private work with [`super::PrivateWorkFailure::RetriesExhausted`]
/// once the live fence is at least this value and the lease has expired.
pub const PRIVATE_WORK_ATTEMPT_LIMIT: u64 = 3;

pub(super) const OFFERED: &str = "trogonai.teams.work.v1alpha1.WorkOffered";
pub(super) const PRIVATE_OFFERED: &str = "trogonai.teams.work.v1alpha1.WorkPrivateOffered";
pub(super) const CLAIMED: &str = "trogonai.teams.work.v1alpha1.WorkClaimed";
pub(super) const RENEWED: &str = "trogonai.teams.work.v1alpha1.WorkRenewed";
pub(super) const COMPLETED: &str = "trogonai.teams.work.v1alpha1.WorkCompleted";
pub(super) const CANCELLED: &str = "trogonai.teams.work.v1alpha1.WorkCancelled";
