/// Counted rules held before windows that are over are dropped to make room.
/// Rules whose window is still open are never dropped, so a policy cannot
/// shed a count by naming many rules.
pub(super) const MAX_COUNTED_RULES: usize = 1024;
