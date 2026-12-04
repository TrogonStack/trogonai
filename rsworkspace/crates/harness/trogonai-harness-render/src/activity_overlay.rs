//! Resolve transient activity placement and its terminal row reservations.

/// A resolved placement for activity content in the frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivityPlacement {
    /// No activity content is placed.
    None,
    /// Activity is rendered in the transient band.
    TransientRow {
        /// One based row containing the activity.
        row: u16,
        /// Number of rows occupied by the activity.
        row_count: u16,
        /// Rows between the first relevant row and the activity.
        gap_above_rows: u16,
        /// Rows that must remain clear below the activity.
        footer_clearance_rows: u16,
        /// One based row containing the tool activity, when present.
        tool_row: Option<u16>,
    },
    /// Activity is rendered as an entry overlay at this one based row.
    OverlayEntry(u16),
}

impl ActivityPlacement {
    /// Returns the number of footer rows reserved by transient activity.
    #[must_use]
    pub const fn reserved_footer_rows(self) -> u16 {
        match self {
            Self::TransientRow {
                footer_clearance_rows, ..
            } => footer_clearance_rows,
            Self::None | Self::OverlayEntry(_) => 0,
        }
    }

    /// Returns whether transient activity reserves any footer rows.
    #[must_use]
    pub const fn reserves_footer_row(self) -> bool {
        self.reserved_footer_rows() > 0
    }

    /// Returns the first one based row reserved by transient activity.
    #[must_use]
    pub const fn reserved_top_row(self) -> Option<u16> {
        match self {
            Self::TransientRow {
                row,
                gap_above_rows,
                tool_row,
                ..
            } => {
                let first_row = match tool_row {
                    Some(tool_row) => tool_row,
                    None => row,
                };
                if first_row <= gap_above_rows {
                    Some(1)
                } else {
                    Some(first_row - gap_above_rows)
                }
            }
            Self::None | Self::OverlayEntry(_) => None,
        }
    }

    /// Returns all transcript rows reserved by transient activity.
    #[must_use]
    pub const fn transcript_reservation_rows(self) -> u16 {
        match self {
            Self::TransientRow {
                row,
                row_count,
                gap_above_rows,
                footer_clearance_rows,
                tool_row,
            } => {
                let tool_distance = match tool_row {
                    Some(tool_row) => row.saturating_sub(tool_row),
                    None => 0,
                };
                gap_above_rows
                    .saturating_add(tool_distance)
                    .saturating_add(row_count)
                    .saturating_add(footer_clearance_rows)
            }
            Self::None | Self::OverlayEntry(_) => 0,
        }
    }

    /// Returns the first row required by the footer after transient activity.
    #[must_use]
    pub const fn required_footer_top(self) -> Option<u16> {
        match self {
            Self::TransientRow {
                row,
                row_count,
                footer_clearance_rows,
                ..
            } => Some(row.saturating_add(row_count).saturating_add(footer_clearance_rows)),
            Self::None | Self::OverlayEntry(_) => None,
        }
    }

    /// Returns the activity row, when the placement has one.
    #[must_use]
    pub const fn row(self) -> Option<u16> {
        match self {
            Self::TransientRow { row, .. } | Self::OverlayEntry(row) => Some(row),
            Self::None => None,
        }
    }

    /// Returns the number of primary rows occupied by the placement.
    #[must_use]
    pub const fn primary_row_count(self) -> u16 {
        match self {
            Self::TransientRow { row_count, .. } => row_count,
            Self::OverlayEntry(_) => 1,
            Self::None => 0,
        }
    }

    /// Returns the tool row for transient activity, when present.
    #[must_use]
    pub const fn tool_row(self) -> Option<u16> {
        match self {
            Self::TransientRow { tool_row, .. } => tool_row,
            Self::None | Self::OverlayEntry(_) => None,
        }
    }
}

/// Inputs used to resolve an activity placement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Input {
    /// Whether an active thinking label is present.
    pub active_label_present: bool,
    /// Number of rows occupied by activity, clamped to at least one.
    pub activity_rows: u16,
    /// Whether a tool row precedes the activity.
    pub tool_before_activity: bool,
    /// Current one based cursor row.
    pub cursor_row: u16,
    /// Current one based cursor column.
    pub cursor_col: u16,
    /// Rows between the cursor and transient activity.
    pub transient_gap_rows: u16,
    /// Whether mid line activity may be placed.
    pub place_mid_line_active: bool,
    /// Whether an entry is bound to the current stream.
    pub entry_bound_active: bool,
    /// Whether the current stream is active.
    pub stream_active: bool,
    /// Footer top used for sticky extra activity.
    pub footer_top_for_extra: u16,
    /// Rows that must remain clear below transient activity.
    pub footer_clearance_rows: u16,
}

/// Resolves the placement of activity content for one frame.
#[must_use]
pub fn resolve(input: Input) -> ActivityPlacement {
    let activity_rows = input.activity_rows.max(1);
    if input.tool_before_activity {
        let tool_row = if input.cursor_col == 1 {
            input.cursor_row.saturating_add(input.transient_gap_rows)
        } else if input.place_mid_line_active {
            input
                .cursor_row
                .saturating_add(input.transient_gap_rows)
                .saturating_add(1)
        } else {
            return ActivityPlacement::None;
        };
        return ActivityPlacement::TransientRow {
            row: tool_row.saturating_add(2),
            row_count: activity_rows,
            gap_above_rows: input.transient_gap_rows,
            footer_clearance_rows: input.footer_clearance_rows,
            tool_row: Some(tool_row),
        };
    }

    if input.active_label_present {
        let gap_rows = input.transient_gap_rows;
        if input.cursor_col == 1 {
            return ActivityPlacement::TransientRow {
                row: input.cursor_row.saturating_add(gap_rows),
                row_count: activity_rows,
                gap_above_rows: gap_rows,
                footer_clearance_rows: input.footer_clearance_rows,
                tool_row: None,
            };
        }
        if input.place_mid_line_active {
            return ActivityPlacement::TransientRow {
                row: input.cursor_row.saturating_add(gap_rows).saturating_add(1),
                row_count: activity_rows,
                gap_above_rows: gap_rows,
                footer_clearance_rows: input.footer_clearance_rows,
                tool_row: None,
            };
        }
    }

    if !input.active_label_present && input.entry_bound_active && input.stream_active {
        if input.cursor_col == 1 {
            return ActivityPlacement::TransientRow {
                row: input.cursor_row,
                row_count: 1,
                gap_above_rows: 0,
                footer_clearance_rows: input.footer_clearance_rows,
                tool_row: None,
            };
        }
        let sticky_row = if input.footer_top_for_extra > 1 {
            input.footer_top_for_extra - 1
        } else {
            input.footer_top_for_extra
        };
        return ActivityPlacement::TransientRow {
            row: sticky_row,
            row_count: 1,
            gap_above_rows: 0,
            footer_clearance_rows: input.footer_clearance_rows,
            tool_row: None,
        };
    }

    ActivityPlacement::None
}

/// Suppresses an entry overlay while a banner is active.
pub fn suppress_entry_overlay_for_banner(activity: &mut ActivityPlacement, banner_active: bool) {
    if !banner_active {
        return;
    }
    if matches!(activity, ActivityPlacement::OverlayEntry(_)) {
        *activity = ActivityPlacement::None;
    }
}

#[cfg(test)]
mod tests;
