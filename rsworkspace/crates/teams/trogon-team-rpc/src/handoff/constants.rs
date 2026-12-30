use std::time::Duration;

// A deployable single-Project host has an explicit upper bound on global enumeration.
pub(super) const PEER_LIMIT: usize = 128;
pub(super) const MESSAGE_LIMIT: usize = 16;
pub(super) const ACTIVITY_LIMIT: usize = 100;
pub(super) const RECONCILE_INTERVAL: Duration = Duration::from_secs(2);
pub(super) const MAX_LEASE_MS: u64 = 60 * 60 * 1000;
// Legacy ListEligibleWork and explicit page_size both cap returned offers here.
// Reservation accounting still scans farther; never treat this as a scan ceiling.
pub(super) const ELIGIBLE_PAGE_LIMIT: usize = 128;
// Never interpret an incomplete reservation scan as spare capacity.
pub(super) const RESERVATION_SCAN_LIMIT: usize = 4_096;

/// Legacy ListChannels and explicit page_size both cap returned summaries here.
pub(super) const CHANNEL_PAGE_LIMIT: usize = 128;
/// Keyset discovery scans this many sorted channel IDs before slicing a page.
pub(super) const CHANNEL_SCAN_LIMIT: usize = 4_096;

pub(super) const REVIEW_PREFIX: &str = "cycle-review-";
pub(super) const PENDING_SCAN_LIMIT: usize = 4_096;

// run_claimed records a busy heartbeat, preparation, a turn reservation,
// a reply and acknowledgment. Periodic heartbeats and retries cost extra.
pub(super) const PRIVATE_PROCESSING_EVENTS: u64 = 5;
