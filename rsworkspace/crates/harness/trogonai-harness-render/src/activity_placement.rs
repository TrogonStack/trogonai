//! Map projected activity through solved frame geometry.

use trogonai_harness_output::ActivityProjection;

use crate::activity_overlay::ActivityPlacement;
use crate::frame_layout::{ActivityState, FrameLayout};

/// Resolves projected activity against the rows assigned by the frame solver.
#[must_use]
pub fn resolve(projection: &ActivityProjection, activity: ActivityState, layout: FrameLayout) -> ActivityPlacement {
    match projection {
        ActivityProjection::None => ActivityPlacement::None,
        ActivityProjection::ToolSlot {
            active, thinking_label, ..
        } => {
            if *active {
                resolve_tool_slot(thinking_label.is_some(), activity, layout)
            } else {
                ActivityPlacement::None
            }
        }
        ActivityProjection::TurnThinking { .. } => resolve_transient(activity, layout),
    }
}

fn resolve_tool_slot(thinking_label_present: bool, activity: ActivityState, layout: FrameLayout) -> ActivityPlacement {
    let placement = resolve_transient(activity, layout);
    if !thinking_label_present {
        return placement;
    }
    match placement {
        ActivityPlacement::TransientRow {
            row,
            row_count,
            gap_above_rows,
            footer_clearance_rows,
            ..
        } => match layout.tool_activity_row {
            Some(tool_row) => ActivityPlacement::TransientRow {
                row,
                row_count,
                gap_above_rows,
                footer_clearance_rows,
                tool_row: Some(tool_row),
            },
            None => placement,
        },
        ActivityPlacement::None | ActivityPlacement::OverlayEntry(_) => placement,
    }
}

fn resolve_transient(activity: ActivityState, layout: FrameLayout) -> ActivityPlacement {
    match activity {
        ActivityState::Thinking(thinking) => match layout.activity_row {
            Some(row) => ActivityPlacement::TransientRow {
                row,
                row_count: layout.activity_rows.max(1),
                gap_above_rows: thinking.gap_above_activity,
                footer_clearance_rows: thinking.footer_gap_after_activity,
                tool_row: None,
            },
            None => ActivityPlacement::None,
        },
        ActivityState::OverlayEntry(row) if layout.transcript_area.contains_row(row) => {
            ActivityPlacement::OverlayEntry(row)
        }
        ActivityState::None | ActivityState::OverlayEntry(_) => ActivityPlacement::None,
    }
}

#[cfg(test)]
mod tests;
