//! Paint animated and static activity labels into an owned frame surface.

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use thiserror::Error;
use trogonai_harness_host::Tracer;
use trogonai_harness_text::width::{
    ansi_sequence_end, display_unit_at, prefix_by_width_ignoring_ansi, status_prefix_end,
    suffix_by_width_ignoring_ansi, trim_break_whitespace, visible_width_ignoring_ansi, wrap_cut_ignoring_ansi,
};

use crate::activity_overlay::ActivityPlacement;
use crate::facade::{RESET_STYLE, RenderTheme};
use crate::frame_surface::{FrameSurface, FrameSurfaceError, OwnerWritePolicy};
use crate::paint_plan::{ActivityPaintResult, CellOwner};
use crate::render_request::{ANIMATION_PADDING, BLINK_HALF_PERIOD_FRAMES};

mod constants;
use constants::{SURFACE_SHIMMER_PAINT_TRACE_PREFIX, TEXT_BUFFER_CAPACITY};

/// Input used to paint one activity label.
#[derive(Clone, Copy, Debug)]
pub struct ActivityPaintInput<'a> {
    /// Primary activity label.
    pub label: &'a str,
    /// Tool activity label, when a separate or fallback tool row is planned.
    pub tool_label: Option<&'a str>,
    /// Current animation phase.
    pub shimmer_pos: i16,
    /// Presentation style for the primary label.
    pub style: ActivityPaintStyle,
    /// Wall-clock blink state, falling back to frame phase when absent.
    pub thinking_blink: Option<bool>,
}

impl<'a> ActivityPaintInput<'a> {
    /// Builds a thinking-style activity input.
    #[must_use]
    pub const fn thinking(label: &'a str, shimmer_pos: i16) -> Self {
        Self {
            label,
            tool_label: None,
            shimmer_pos,
            style: ActivityPaintStyle::Thinking,
            thinking_blink: None,
        }
    }
}

/// Presentation applied to an activity label.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ActivityPaintStyle {
    /// Animated thinking marker and bright label.
    #[default]
    Thinking,
    /// Animated tool marker with unchanged tool text.
    ToolMarker,
    /// Muted static status.
    Neutral,
    /// Warning static status.
    Warning,
    /// Successful static status.
    Success,
    /// Failed static status.
    Danger,
}

/// Painting an activity label failed.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum ActivityPaintError {
    /// A planned tool row had no tool label to paint.
    #[error("planned tool activity is missing its label")]
    MissingToolActivityLabel,
    /// The frame surface rejected the write.
    #[error(transparent)]
    Surface(#[from] FrameSurfaceError),
}

fn activity_row_label(label: &str) -> &str {
    let newline = label.find('\n').unwrap_or(label.len());
    let carriage_return = label.find('\r').unwrap_or(label.len());
    &label[..newline.min(carriage_return)]
}

const fn omission_marker(cols: u16) -> &'static str {
    match cols {
        0 => "",
        1 => ".",
        2 => "..",
        _ => "...",
    }
}

fn preview_activity_row_label(label: &str, cols: u16) -> Cow<'_, str> {
    let row = activity_row_label(label);
    if visible_width_ignoring_ansi(row) <= usize::from(cols) {
        return Cow::Borrowed(row);
    }

    let marker = omission_marker(cols);
    let prefix = prefix_by_width_ignoring_ansi(row, usize::from(cols).saturating_sub(marker.len()));
    Cow::Owned(format!("{prefix}{marker}"))
}

fn append_static_activity_line(
    out: &mut String,
    prefix: &str,
    continuation_indent_width: usize,
    chunk: &str,
    first: bool,
) {
    if !first {
        out.push('\n');
    }
    if first {
        out.push_str(prefix);
    } else {
        out.extend(std::iter::repeat_n(' ', continuation_indent_width));
    }
    out.push_str(chunk);
}

fn wrapped_static_activity_label(
    label: &str,
    cols: u16,
    max_rows: u16,
    preserve_trailing_context: bool,
) -> Cow<'_, str> {
    let row = activity_row_label(label);
    if max_rows <= 1 || visible_width_ignoring_ansi(row) <= usize::from(cols) {
        return preview_activity_row_label(row, cols);
    }

    let mut out = String::new();
    let safe_cols = usize::from(cols).max(1);
    let prefix_end = status_prefix_end(row);
    let prefix = &row[..prefix_end];
    let prefix_width = visible_width_ignoring_ansi(prefix);
    let continuation_indent_width = prefix_width.max(1);
    let mut remaining = &row[prefix_end..];
    let mut row_count = 0_u16;
    let mut first = true;

    while !remaining.is_empty() && row_count < max_rows {
        let indent_width = if first { prefix_width } else { continuation_indent_width };
        let available = safe_cols.saturating_sub(indent_width).max(1);
        let last_row = row_count.saturating_add(1) == max_rows;
        if last_row && visible_width_ignoring_ansi(remaining) > available {
            let marker = omission_marker(u16::try_from(available).unwrap_or(u16::MAX));
            let content_width = available.saturating_sub(marker.len());
            if preserve_trailing_context {
                let suffix = suffix_by_width_ignoring_ansi(remaining, content_width);
                append_static_activity_line(&mut out, prefix, continuation_indent_width, marker, first);
                out.push_str(suffix);
            } else {
                let mut chunk = wrap_cut_ignoring_ansi(remaining, content_width);
                if chunk.is_empty() && content_width > 0 {
                    let unit = display_unit_at(remaining, 0);
                    chunk = &remaining[..unit.byte_len()];
                }
                append_static_activity_line(&mut out, prefix, continuation_indent_width, chunk, first);
                out.push_str(marker);
            }
            remaining = "";
        } else {
            let mut chunk = wrap_cut_ignoring_ansi(remaining, available);
            if chunk.is_empty() {
                let unit = display_unit_at(remaining, 0);
                chunk = &remaining[..unit.byte_len()];
            }
            append_static_activity_line(&mut out, prefix, continuation_indent_width, chunk, first);
            remaining = trim_break_whitespace(&remaining[chunk.len()..]);
        }
        row_count = row_count.saturating_add(1);
        first = false;
    }

    Cow::Owned(out)
}

/// Paints activity into the row selected by the surface's paint plan.
pub fn paint_activity_into_surface(
    surface: &mut FrameSurface,
    input: ActivityPaintInput<'_>,
    theme: &RenderTheme,
    tracer: Option<&Tracer>,
) -> Result<ActivityPaintResult, ActivityPaintError> {
    match surface.plan.activity {
        ActivityPlacement::None => Ok(ActivityPaintResult {
            painted: false,
            row: 0,
            overlay: false,
        }),
        ActivityPlacement::TransientRow { row, tool_row, .. } => {
            if let Some(tool_row) = tool_row {
                let tool_label = input.tool_label.ok_or(ActivityPaintError::MissingToolActivityLabel)?;
                paint_planned_activity_row(
                    surface,
                    ActivityPaintInput {
                        label: tool_label,
                        tool_label: None,
                        shimmer_pos: input.shimmer_pos,
                        style: ActivityPaintStyle::ToolMarker,
                        thinking_blink: None,
                    },
                    tool_row,
                    false,
                    theme,
                    tracer,
                )?;
            }
            let primary = if tool_row.is_none() {
                input.tool_label.map_or(input, |tool_label| ActivityPaintInput {
                    label: tool_label,
                    tool_label: None,
                    shimmer_pos: input.shimmer_pos,
                    style: ActivityPaintStyle::ToolMarker,
                    thinking_blink: None,
                })
            } else {
                input
            };
            paint_planned_activity_row(surface, primary, row, false, theme, tracer)
        }
        ActivityPlacement::OverlayEntry(row) => paint_planned_activity_row(surface, input, row, true, theme, tracer),
    }
}

fn paint_planned_activity_row(
    surface: &mut FrameSurface,
    input: ActivityPaintInput<'_>,
    row: u16,
    overlay: bool,
    theme: &RenderTheme,
    tracer: Option<&Tracer>,
) -> Result<ActivityPaintResult, ActivityPaintError> {
    let in_band = if overlay {
        surface.plan.transcript_band.contains_row(row)
    } else {
        surface.plan.activity_band.contains_row(row)
    };
    if !in_band {
        return Err(FrameSurfaceError::WriteOutsideBand.into());
    }

    trace_surface_shimmer_paint(surface, row, input.label, tracer);

    let max_rows = if overlay {
        1
    } else {
        surface.plan.activity_band.bottom.saturating_sub(row).saturating_add(1)
    };
    let static_status = match input.style {
        ActivityPaintStyle::Neutral
        | ActivityPaintStyle::Warning
        | ActivityPaintStyle::Success
        | ActivityPaintStyle::Danger => true,
        ActivityPaintStyle::Thinking | ActivityPaintStyle::ToolMarker => false,
    };
    let preserve_trailing_context = match input.style {
        ActivityPaintStyle::Warning | ActivityPaintStyle::Danger => true,
        ActivityPaintStyle::Thinking
        | ActivityPaintStyle::ToolMarker
        | ActivityPaintStyle::Neutral
        | ActivityPaintStyle::Success => false,
    };
    let preview = if static_status {
        wrapped_static_activity_label(
            input.label,
            surface.plan.layout.cols(),
            max_rows,
            preserve_trailing_context,
        )
    } else {
        preview_activity_row_label(input.label, surface.plan.layout.cols())
    };
    let text = match input.style {
        ActivityPaintStyle::Thinking => write_thinking_blink_text(
            &preview,
            input
                .thinking_blink
                .unwrap_or_else(|| marker_blink_visible(input.shimmer_pos)),
            theme,
        ),
        ActivityPaintStyle::ToolMarker => write_tool_marker_blink_text(&preview, input.shimmer_pos, theme),
        ActivityPaintStyle::Neutral => write_static_styled_text(&preview, &theme.dim_style),
        ActivityPaintStyle::Warning => write_static_styled_text(&preview, &theme.warning_style),
        ActivityPaintStyle::Success => write_static_styled_text(&preview, &theme.green_style),
        ActivityPaintStyle::Danger => write_static_styled_text(&preview, &theme.red_style),
    };
    let rows = if static_status && max_rows > 1 { max_rows } else { 1 };
    let policy = if overlay {
        OwnerWritePolicy::ActivityOverTranscript
    } else {
        OwnerWritePolicy::SameOwner
    };
    let result = surface.write_ansi_band_no_wrap(row, rows, text.as_bytes(), CellOwner::Activity, policy)?;
    debug_assert!(result.rows_touched <= max_rows);

    Ok(ActivityPaintResult {
        painted: true,
        row,
        overlay,
    })
}

fn marker_blink_visible(shimmer_pos: i16) -> bool {
    (shimmer_pos + ANIMATION_PADDING).rem_euclid(2 * BLINK_HALF_PERIOD_FRAMES) < BLINK_HALF_PERIOD_FRAMES
}

fn write_thinking_blink_text<'a>(label: &'a str, marker_visible: bool, theme: &RenderTheme) -> Cow<'a, str> {
    const MARKER: &str = "\u{2022}";
    let Some(rest) = label.strip_prefix(MARKER) else {
        return write_static_styled_text(label, &theme.dim_style);
    };

    let marker = if marker_visible {
        format!("{}{MARKER}{RESET_STYLE}", theme.permission_auto_style)
    } else {
        " ".to_owned()
    };
    let styled_rest = if let Some(token_suffix) = rest.find(" (\u{2191}") {
        format!(
            "{}{}{}{}{RESET_STYLE}",
            theme.permission_auto_style,
            &rest[..token_suffix],
            theme.dim_style,
            &rest[token_suffix..]
        )
    } else {
        format!("{}{rest}{RESET_STYLE}", theme.permission_auto_style)
    };
    if marker.len() + styled_rest.len() > TEXT_BUFFER_CAPACITY {
        Cow::Borrowed(label)
    } else {
        Cow::Owned(format!("{marker}{styled_rest}"))
    }
}

fn write_static_styled_text<'a>(label: &'a str, style: impl AsRef<str>) -> Cow<'a, str> {
    let style = style.as_ref();
    if style.len() + label.len() + RESET_STYLE.len() > TEXT_BUFFER_CAPACITY {
        Cow::Borrowed(label)
    } else {
        Cow::Owned(format!("{style}{label}{RESET_STYLE}"))
    }
}

fn write_tool_marker_blink_text<'a>(label: &'a str, shimmer_pos: i16, theme: &RenderTheme) -> Cow<'a, str> {
    let mut marker_start = 0;
    while marker_start < label.len() && label.as_bytes()[marker_start] == 0x1b {
        let ansi_end = ansi_sequence_end(label, marker_start);
        if ansi_end <= marker_start {
            break;
        }
        marker_start = ansi_end;
    }
    let marker_unit = display_unit_at(label, marker_start);
    if marker_unit.byte_len() == 0 {
        return Cow::Borrowed(label);
    }
    let marker_end = marker_start.saturating_add(marker_unit.byte_len()).min(label.len());
    let marker = &label[marker_start..marker_end];
    if !matches!(marker, "\u{25cf}" | "\u{2514}") {
        return Cow::Borrowed(label);
    }

    let animated_marker = if marker_blink_visible(shimmer_pos) {
        format!(
            "{}{}{RESET_STYLE}",
            theme.permission_auto_style,
            &label[marker_start..marker_end]
        )
    } else {
        " ".to_owned()
    };
    let prefix = &label[..marker_start];
    let suffix = &label[marker_end..];
    let required = prefix.len() * 2 + animated_marker.len() + suffix.len() + RESET_STYLE.len();
    if required > TEXT_BUFFER_CAPACITY {
        return Cow::Borrowed(label);
    }
    Cow::Owned(format!("{prefix}{animated_marker}{prefix}{suffix}{RESET_STYLE}"))
}

fn trace_surface_shimmer_paint(surface: &FrameSurface, row: u16, label: &str, tracer: Option<&Tracer>) {
    let Some(tracer) = tracer else {
        return;
    };
    let mut hasher = DefaultHasher::new();
    label.hash(&mut hasher);
    tracer.log(
        "paint",
        &format!(
            "{SURFACE_SHIMMER_PAINT_TRACE_PREFIX} row={row} visible={} over_footer={} label_bytes={} label_hash={:x}",
            row >= 1 && row <= surface.plan.layout.rows(),
            surface.plan.footer_band.contains_row(row),
            label.len(),
            hasher.finish(),
        ),
    );
}

#[cfg(test)]
mod tests;
