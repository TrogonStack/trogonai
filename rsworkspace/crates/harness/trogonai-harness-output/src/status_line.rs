//! The session status line: model, effort, title, sandbox, context and
//! workspace identity, composed as plain text within a width and a byte
//! budget.
//!
//! It names no terminal and no theme, so a headless surface (ACP, `ask`)
//! can describe a running subagent without depending on the renderer; the
//! renderer builds its themed hint line on top of the same segments.

mod constants;
use constants::MAX_SESSION_TITLE_CELLS;
pub use constants::{STATUSLINE_SEPARATOR, SUBAGENT_STATUS_WIDTH};

use trogonai_harness_text::terminal::Escaped;
use trogonai_harness_text::width::{
    prefix_by_width, prefix_by_width_ignoring_ansi, visible_width, visible_width_ignoring_ansi,
};
use trogonai_harness_types::ReasoningEffort;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClippedSegment<'a> {
    bytes: &'a str,
    marker_before: bool,
    marker_after: bool,
}

fn clipped_workspace_suffix(encoded: &str, max_width: usize) -> ClippedSegment<'_> {
    if visible_width(encoded) <= max_width {
        return ClippedSegment {
            bytes: encoded,
            marker_before: false,
            marker_after: false,
        };
    }
    if max_width <= 1 {
        return ClippedSegment {
            bytes: "",
            marker_before: max_width == 1,
            marker_after: false,
        };
    }
    let bytes = Escaped::new(encoded)
        .map(|escaped| escaped.suffix_by_width(max_width - 1))
        .unwrap_or("");
    ClippedSegment {
        bytes,
        marker_before: true,
        marker_after: false,
    }
}

fn clipped_branch_prefix(encoded: &str, max_width: usize) -> ClippedSegment<'_> {
    if visible_width(encoded) <= max_width {
        return ClippedSegment {
            bytes: encoded,
            marker_before: false,
            marker_after: false,
        };
    }
    if max_width <= 1 {
        return ClippedSegment {
            bytes: "",
            marker_before: false,
            marker_after: max_width == 1,
        };
    }
    let bytes = Escaped::new(encoded)
        .map(|escaped| escaped.prefix_by_width(max_width - 1))
        .unwrap_or("");
    ClippedSegment {
        bytes,
        marker_before: false,
        marker_after: true,
    }
}

fn append_clipped_identity_part(output: &mut String, clipped: ClippedSegment<'_>) -> bool {
    if clipped.marker_before {
        output.push('…');
    }
    output.push_str(clipped.bytes);
    if clipped.marker_after {
        output.push('…');
    }
    true
}

fn compose_workspace_identity(statusline: StatuslineItems<'_>, max_width: usize, max_bytes: usize) -> Option<String> {
    if statusline.workspace_label.is_empty() || max_width == 0 || max_bytes == 0 {
        return None;
    }

    let mut width_budget = max_width.min(max_bytes);
    while width_budget > 0 {
        let mut identity = String::new();
        if let Some(branch) = statusline.git_branch
            && !branch.is_empty()
            && width_budget >= 7
        {
            let branch_width = visible_width(branch);
            let max_branch_width = width_budget.saturating_sub(4);
            let branch_budget = branch_width.min(max_branch_width).min(4_usize.max(width_budget / 2));
            let path_budget = width_budget.saturating_sub(3 + branch_budget);
            let path = clipped_workspace_suffix(statusline.workspace_label, path_budget);
            let branch_label = clipped_branch_prefix(branch, branch_budget);
            identity.clear();
            if append_clipped_identity_part(&mut identity, path) && identity.len() + 2 <= max_bytes {
                identity.push_str(" (");
                if append_clipped_identity_part(&mut identity, branch_label) && identity.len() < max_bytes {
                    identity.push(')');
                    if identity.len() <= max_bytes {
                        return Some(identity);
                    }
                }
            }
            width_budget -= 1;
            continue;
        }

        identity.clear();
        let path = clipped_workspace_suffix(statusline.workspace_label, width_budget);
        if append_clipped_identity_part(&mut identity, path) && identity.len() <= max_bytes {
            return Some(identity);
        }
        width_budget -= 1;
    }
    None
}

fn append_workspace_identity(
    output: &mut String,
    status_limit: usize,
    statusline: StatuslineItems<'_>,
    output_capacity: usize,
) {
    if statusline.workspace_label.is_empty() {
        return;
    }
    let used_width = visible_width_ignoring_ansi(output);
    let separator_width = if output.is_empty() {
        0
    } else {
        visible_width(STATUSLINE_SEPARATOR)
    };
    if used_width + separator_width >= status_limit {
        return;
    }

    let separator_bytes = if output.is_empty() {
        0
    } else {
        STATUSLINE_SEPARATOR.len()
    };
    if output.len() + separator_bytes >= output_capacity {
        return;
    }

    let available_width = status_limit - used_width - separator_width;
    let available_bytes = output_capacity - output.len() - separator_bytes;
    let Some(identity) = compose_workspace_identity(statusline, available_width, available_bytes) else {
        return;
    };
    append_status_segment(output, &identity, output_capacity);
}

/// Optional values appended to the status line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatuslineItems<'a> {
    /// Terminal-safe workspace path label.
    pub workspace_label: &'a str,
    /// Terminal-safe branch or detached-head label.
    pub git_branch: Option<&'a str>,
    /// Active sandbox label.
    pub sandbox_label: Option<&'a str>,
    /// Context tokens used.
    pub context_used: u64,
    /// Total context-token capacity.
    pub context_total: Option<u32>,
    /// Cached session title.
    pub session_title: Option<&'a str>,
    /// How much of the provider plan's fullest limit window is used, already
    /// worded.
    pub plan_limit: Option<&'a str>,
}

/// Appends the model, effort, fast, title, sandbox, context and workspace
/// segments every status line shares, within `status_limit` cells and
/// `output_capacity` bytes.
#[allow(clippy::too_many_arguments)]
pub fn append_session_status_segments(
    output: &mut String,
    model_label: &str,
    effort: &ReasoningEffort,
    model_supports_effort: bool,
    fast_indicator_active: bool,
    statusline: StatuslineItems<'_>,
    status_limit: usize,
    output_capacity: usize,
) {
    append_status_segment(output, model_label, output_capacity);
    if model_supports_effort && !effort.is_default() {
        append_status_segment(output, effort.display_label(), output_capacity);
    }
    if fast_indicator_active {
        append_status_segment(output, "⚡︎", output_capacity);
    }
    if let Some(title) = statusline.session_title {
        append_status_segment(output, prefix_by_width(title, MAX_SESSION_TITLE_CELLS), output_capacity);
    }
    if let Some(label) = statusline.sandbox_label {
        append_status_segment(output, &format!("sandbox:{label}"), output_capacity);
    }
    if statusline.context_used > 0 {
        let used_k = statusline.context_used / 1000;
        if let Some(total) = statusline.context_total {
            let total_k = u64::from(total) / 1000;
            let percentage = if total > 0 {
                statusline.context_used * 100 / u64::from(total)
            } else {
                0
            };
            append_status_segment(output, &format!("{used_k}k/{total_k}k {percentage}%"), output_capacity);
        } else {
            append_status_segment(output, &format!("{used_k}k"), output_capacity);
        }
    }
    if let Some(plan) = statusline.plan_limit {
        append_status_segment(output, plan, output_capacity);
    }
    append_workspace_identity(output, status_limit, statusline, output_capacity);
}

/// Builds a session status line from model, effort, and context facts.
#[must_use]
pub fn build_session_status_line(
    model: &str,
    effort: &ReasoningEffort,
    model_supports_effort: bool,
    statusline: StatuslineItems<'_>,
    width: u16,
    output_capacity: usize,
) -> String {
    if width == 0 {
        return String::new();
    }
    let mut output = String::with_capacity(256);
    let status_limit = usize::from(width).min(output_capacity);
    append_session_status_segments(
        &mut output,
        &compact_model_label(model),
        effort,
        model_supports_effort,
        false,
        statusline,
        status_limit,
        output_capacity,
    );
    prefix_by_width_ignoring_ansi(&output, status_limit).to_owned()
}

/// The short label a status line names `model` by.
#[must_use]
pub fn compact_model_label(model: &str) -> String {
    let bare = model.rsplit('/').next().unwrap_or(model);
    let Some(name) = bare.strip_prefix("claude-") else {
        return bare.to_owned();
    };
    for (prefix, label) in [("opus-", "opus "), ("sonnet-", "sonnet "), ("haiku-", "haiku ")] {
        if let Some(rest) = name.strip_prefix(prefix) {
            return format!("{label}{rest}");
        }
    }
    name.to_owned()
}

/// Appends one segment after a separator, or nothing when it would not fit
/// in `capacity` bytes.
pub fn append_status_segment(output: &mut String, segment: &str, capacity: usize) {
    if segment.is_empty() {
        return;
    }
    let separator_len = if output.is_empty() {
        0
    } else {
        STATUSLINE_SEPARATOR.len()
    };
    if output.len() + separator_len + segment.len() > capacity {
        return;
    }
    if separator_len > 0 {
        output.push_str(STATUSLINE_SEPARATOR);
    }
    output.push_str(segment);
}

#[cfg(test)]
mod tests;
