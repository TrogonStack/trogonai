/// Longest model slug a report will carry.
pub(super) const MAX_MODEL_BYTES: usize = 1024;

/// Most distinct models one report will break down.
pub(super) const MAX_MODELS: usize = 128;

/// What a report prints in place of a date it cannot name.
pub const UNKNOWN_DATE: &str = "Unknown";

/// Month names as a report abbreviates them.
pub(super) const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
