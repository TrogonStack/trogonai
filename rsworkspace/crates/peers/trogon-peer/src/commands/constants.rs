pub(super) const ATTACHMENT_LEASE: chrono::Duration = chrono::Duration::seconds(10);

/// Permanent automatic-turn admissions for one prepared message across lease generations.
pub const MANAGED_TURN_LIMIT: u32 = 3;
