/// How many entries a listing shows before it says there are more.
pub const DEFAULT_MAX_LIST_ENTRIES: usize = 100;

/// What a listing says first when the host stopped reading the directory
/// before its end.
pub const SCAN_LIMITED_NOTICE: &str = "Directory scan limited; additional entries may be omitted.";

/// What a listing says when it shows no entries.
pub(super) const EMPTY_MARKER: &str = "(empty)\n";

/// What a limited scan says when it read only hidden names.
pub(super) const SCANNED_EMPTY_MARKER: &str = "(no visible entries in scanned subset)\n";
