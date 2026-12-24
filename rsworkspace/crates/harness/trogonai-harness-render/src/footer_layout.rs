//! Row accounting for the terminal footer.
//!
//! Arithmetic saturates at the row representation's limits.

/// The rows occupied by one resolved footer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FooterRows {
    /// Outer top of the footer.
    pub top: u16,
    /// Row containing the footer's top divider.
    pub top_divider: u16,
    /// Row containing the state banner.
    pub banner: u16,
    /// Whether a banner occupies rows above the top divider.
    pub banner_active: bool,
    /// Number of rows occupied by the banner.
    pub banner_rows: u16,
    /// Base row of the input area.
    pub input_base: u16,
    /// Row containing the picker divider.
    pub picker_divider: u16,
    /// First row occupied by picker content.
    pub picker_start: u16,
    /// Row containing the bottom divider.
    pub bottom_divider: u16,
    /// Row containing the footer hint.
    pub hint: u16,
    /// Total rows occupied by the footer.
    pub total_rows: u16,
    /// Rows of composer chrome above the input.
    pub composer_top_chrome_rows: u16,
}

/// Inputs used to resolve the footer's row positions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Input {
    /// Candidate footer top before the activity offset is applied.
    pub footer_top_for_extra: u16,
    /// Number of rows in the terminal.
    pub terminal_rows: u16,
    /// Additional rows reserved above the footer.
    pub activity_offset: u16,
    /// Additional input rows reserved by the surrounding layout.
    pub extra_input_rows: u16,
    /// Additional rows occupied by the input itself.
    pub input_extra: u16,
    /// Whether the composer input is visible.
    pub input_visible: bool,
    /// Rows of composer chrome above the input.
    pub composer_top_chrome_rows: u16,
    /// Rows occupied by picker content.
    pub picker_rows: u16,
    /// Whether a state banner is active.
    pub banner_active: bool,
    /// Explicit rows occupied by the banner, or zero for the default.
    pub banner_rows: u16,
    /// Explicitly allocated footer rows, when the footer is in a fixed band.
    pub allocated_rows: Option<u16>,
}

/// Returns the base rows reserved by the composer and its divider.
#[must_use]
pub fn reserved_base_rows(input_visible: bool, composer_top_chrome_rows: u16) -> u16 {
    if input_visible {
        2_u16.saturating_add(composer_top_chrome_rows)
    } else {
        3
    }
}

/// Resolves the one-based rows occupied by the footer.
#[must_use]
pub fn resolve(input: Input) -> FooterRows {
    if let Some(allocated_rows) = input.allocated_rows {
        return resolve_allocated(input, allocated_rows);
    }

    let composer_top_chrome_rows = if input.input_visible {
        input.composer_top_chrome_rows
    } else {
        1
    };
    let reserved = u32::from(reserved_base_rows(input.input_visible, composer_top_chrome_rows))
        + u32::from(input.extra_input_rows);
    let max_top = if u32::from(input.terminal_rows) > reserved {
        (u32::from(input.terminal_rows) - reserved) as u16
    } else {
        1
    };
    let outer_top = input
        .footer_top_for_extra
        .saturating_add(input.activity_offset)
        .min(max_top);
    let banner_offset = if input.banner_rows > 0 {
        input.banner_rows
    } else if input.banner_active {
        1
    } else {
        0
    };
    let banner_row = outer_top;
    let top_divider = outer_top.saturating_add(banner_offset);

    if !input.input_visible {
        let picker_start = top_divider.saturating_add(1);
        let bottom_divider = picker_start.saturating_add(input.picker_rows);
        let hint = bottom_divider.saturating_add(1);
        return FooterRows {
            top: outer_top,
            top_divider,
            banner: banner_row,
            banner_active: banner_offset > 0,
            banner_rows: banner_offset,
            input_base: top_divider,
            picker_divider: top_divider,
            picker_start,
            bottom_divider,
            hint,
            total_rows: hint.saturating_sub(outer_top).saturating_add(1),
            composer_top_chrome_rows: 1,
        };
    }

    let input_base = top_divider
        .saturating_add(composer_top_chrome_rows)
        .saturating_add(input.input_extra);
    let picker_divider = input_base.saturating_add(1);
    let bottom_divider = if input.picker_rows > 0 {
        picker_divider.saturating_add(1).saturating_add(input.picker_rows)
    } else {
        picker_divider
    };
    let hint = bottom_divider.saturating_add(1);

    FooterRows {
        top: outer_top,
        top_divider,
        banner: banner_row,
        banner_active: banner_offset > 0,
        banner_rows: banner_offset,
        input_base,
        picker_divider,
        picker_start: picker_divider.saturating_add(1),
        bottom_divider,
        hint,
        total_rows: hint.saturating_sub(outer_top).saturating_add(1),
        composer_top_chrome_rows,
    }
}

fn resolve_allocated(input: Input, requested_rows: u16) -> FooterRows {
    let top = input.footer_top_for_extra.min(input.terminal_rows).max(1);
    let available = input.terminal_rows.saturating_sub(top).saturating_add(1);
    let allocated_rows = requested_rows.min(available).max(1);
    let bottom = top.saturating_add(allocated_rows.saturating_sub(1));
    let requested_banner_rows = if input.banner_rows > 0 {
        input.banner_rows
    } else if input.banner_active {
        1
    } else {
        0
    };
    let banner_rows = requested_banner_rows.min(allocated_rows.saturating_sub(1));
    let top_divider = top.saturating_add(banner_rows);
    let approval_rows = allocated_rows.saturating_sub(banner_rows);
    let picker_start = if approval_rows > 1 {
        top_divider.saturating_add(1)
    } else {
        top_divider
    };
    let bottom_divider = if approval_rows > 1 {
        bottom.saturating_sub(1)
    } else {
        bottom
    };

    FooterRows {
        top,
        top_divider,
        banner: top,
        banner_active: banner_rows > 0,
        banner_rows,
        input_base: top_divider,
        picker_divider: top_divider,
        picker_start,
        bottom_divider,
        hint: bottom,
        total_rows: allocated_rows,
        composer_top_chrome_rows: 1,
    }
}

#[cfg(test)]
mod tests;
