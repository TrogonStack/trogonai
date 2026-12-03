pub(super) const CANCELLATION_FOLLOW_UP: &[u8] = b" \xc2\xb7 What can trogonai do differently?";

pub(super) const CATEGORY_LABELS: [&str; 9] = [
    "read", "list", "write", "edit", "open", "command", "subagent", "browser", "MCP call",
];

pub(super) const COMMAND_CATEGORY_INDEX: usize = 5;

pub(super) const SUBAGENT_CATEGORY_INDEX: usize = 6;

pub(super) const MCP_CATEGORY_INDEX: usize = 8;

pub(super) const MIN_RECLIP_TAIL_BYTES: usize = 16;

/// Multi-word status labels that can lead a command row when no label was recorded.
pub(super) const KNOWN_MULTIWORD_LABELS: &[&[u8]] = &[
    b"Denied by auto agent",
    b"Review evidence incomplete",
    b"Permission required",
    b"Safety caution",
    b"Review unavailable",
    b"Timed out",
];

pub(super) const CANONICAL_STATUS_MARKERS: [&[u8]; 6] = [
    "\u{25cf}".as_bytes(),
    "\u{25aa}".as_bytes(),
    "\u{25a0}".as_bytes(),
    "\u{2298}".as_bytes(),
    "\u{21bb}".as_bytes(),
    "\u{25cc}".as_bytes(),
];
