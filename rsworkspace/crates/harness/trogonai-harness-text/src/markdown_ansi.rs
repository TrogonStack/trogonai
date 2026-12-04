//! The terminal vocabulary the markdown renderer draws with.
//!
//! Theme-dependent escapes come from [`Theme`] the renderer is handed, which is
//! the same answer given per call site instead of per process.

pub use crate::theme::{Theme, activate, builtin, closing_for, current};

/// Copies presentation slots from one theme into another.
pub fn apply_theme(target: &mut Theme, source: &Theme) {
    *target = source.clone();
}

mod constants;
pub use constants::{
    BOLD_CLOSE, BOLD_OPEN, BULLET_MARKER, DIM_CLOSE, DIM_OPEN, HORIZONTAL_RULE_WIDTH, ITALIC_CLOSE, ITALIC_OPEN,
    MAX_LINK_URL_BYTES, MAX_PIPE_BUFFER_BYTES, STRIKE_CLOSE, STRIKE_OPEN, TABLE_COLUMN_SEP, TABLE_HORIZ,
    TABLE_JUNCTION, TASK_COMPLETED_MARKER, TASK_PENDING_MARKER, UNDERLINE_CLOSE, UNDERLINE_OPEN, VERTICAL_RULE_PREFIX,
};

/// Appends `bytes` dimmed.
pub fn write_dim(out: &mut String, bytes: &str) {
    out.push_str(DIM_OPEN);
    out.push_str(bytes);
    out.push_str(DIM_CLOSE);
}

/// Appends a thematic break.
pub fn write_horizontal_rule(out: &mut String) {
    out.push_str(DIM_OPEN);
    for _ in 0..HORIZONTAL_RULE_WIDTH {
        out.push_str(TABLE_HORIZ);
    }
    out.push_str(DIM_CLOSE);
}

#[cfg(test)]
mod tests;
