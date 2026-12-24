//! The shipped ACP modes corresponding to the CLI permission policies.

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_types::ModeId;

use crate::modes::{Mode, Modes, ReadOnlyTools};

mod constants;
pub use constants::DEFAULT_MODE_ID;

/// The identity of the mode a session starts in.
#[must_use]
pub const fn default_mode_id() -> ModeId {
    ModeId::from_static(DEFAULT_MODE_ID)
}

/// The modes this product ships, in ACP order.
#[must_use]
pub fn builtin_modes() -> Vec<Mode> {
    vec![
        Mode::new(default_mode_id(), "Auto")
            .described("Check actions with an automatic safety review instead of asking")
            .confirming(PermissionMode::Auto),
        Mode::new(const { ModeId::from_static("ask") }, "Ask")
            .described("Request permission before making any changes")
            .confirming(PermissionMode::Ask),
        Mode::new(const { ModeId::from_static("full-access") }, "Full access")
            .described("Run every action without asking, outside the sandbox")
            .confirming(PermissionMode::Yolo),
    ]
}

/// The shipped modes as a set, starting in the default one.
///
/// `read_only` is the tool set's own read-only list. Shipped modes admit all
/// tools, so it only matters to an embedder that adds a read-only mode.
#[must_use]
pub fn builtin_mode_set(read_only: ReadOnlyTools) -> Modes {
    Modes::new(default_mode_id(), read_only, builtin_modes())
}

#[cfg(test)]
mod tests;
