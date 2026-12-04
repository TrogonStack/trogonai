//! Which permission mode governs one action, and what each mode means to the model.

use trogonai_harness_contracts::permission::PermissionMode;

/// What a permission mode means for the model's own planning.
///
/// Each sentence ends by saying that tool admission is still authoritative, because the point
/// of telling a model the mode at all is to shape what it attempts, and a model that reads full
/// access as permission to stop checking results has been told the wrong thing.
#[must_use]
pub const fn permission_mode_context(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => {
            "Runtime context: permission mode is ask. Sensitive tool calls may require user approval unless configured rules or session grants already decide them. Tool admission remains authoritative."
        }
        PermissionMode::Auto => {
            "Runtime context: permission mode is auto. After configured rules, session grants, and deterministic safe-tool authority, trogonai sends each unresolved action to a narrow safety reviewer. A clear result authorizes only that exact action. A caution or unavailable result holds only that action and returns advice without opening a permission screen, disabling tools, or ending the turn. Exact cautions are reused for this turn; choose a materially different safe action or explain why no safe path remains. Tool admission and exact live revalidation remain authoritative."
        }
        PermissionMode::Yolo => {
            "Runtime context: permission mode is full access. trogonai permission policy is disabled. Tool lookup, argument validation, execution authority, cancellation, limits, operating-system permissions, and remote authentication remain authoritative."
        }
    }
}

/// The mode one action is decided under.
///
/// A child session may run under its own mode, the root session may publish a
/// live mode, and the turn still carries the mode it opened with. The child
/// wins when present, then the live root, then what was captured when the turn
/// started.
#[must_use]
pub fn permission_mode_for_action(
    captured: PermissionMode,
    root_live: Option<PermissionMode>,
    child_live: Option<PermissionMode>,
) -> PermissionMode {
    child_live.or(root_live).unwrap_or(captured)
}

#[cfg(test)]
mod tests;
