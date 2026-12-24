//! Footer extra invalidation helpers used by surface footer frames.

use crate::paint_plan::{self, FrameInvalidationRange, FrameInvalidationReason, FrameInvalidationSet, PaintPlan};

use super::{SurfaceFooterError, SurfaceFooterShell};

/// Footer shape change that may require invalidation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FooterExtraUpdate {
    /// Measured footer extra rows.
    pub footer_extra: u16,
    /// Measured footer reserved base rows.
    pub footer_reserved_base_rows: u16,
    /// Measured input extra rows.
    pub input_extra: u16,
    /// Whether a banner is active.
    pub banner_active: bool,
    /// Picker rows in the measurement.
    pub picker_rows: u16,
    /// Whether a picker is shown.
    pub show_picker: bool,
}

impl FooterExtraUpdate {
    fn changes_footer_extra(&self, shell: &SurfaceFooterShell<'_>) -> bool {
        self.footer_extra != shell.extra_input_rows()
            || self.footer_reserved_base_rows != shell.footer_reserved_base_rows()
    }
}

/// Invalid footer geometry encountered while deriving an invalidation range.
#[derive(Debug, thiserror::Error)]
pub enum GeometryError {
    /// Footer invalidation geometry has a zero or otherwise invalid boundary.
    #[error("invalid footer invalidation geometry")]
    InvalidFooterInvalidationGeometry,
}

#[derive(Clone, Copy, Debug)]
struct FooterExtraChange {
    update: FooterExtraUpdate,
    top: u16,
}

fn detect_footer_extra_change(shell: &SurfaceFooterShell<'_>, update: FooterExtraUpdate) -> Option<FooterExtraChange> {
    if !update.changes_footer_extra(shell) {
        return None;
    }
    Some(FooterExtraChange {
        update,
        top: footer_extra_invalidation_top(shell),
    })
}

fn apply_footer_extra_change(shell: &mut SurfaceFooterShell<'_>, force_redraw: &mut bool, change: FooterExtraChange) {
    shell.set_extra_input_rows(change.update.footer_extra);
    shell.set_footer_reserved_base_rows(change.update.footer_reserved_base_rows);
    shell.footer_viewport.invalidate_after_external_clear();
    *force_redraw = true;
}

fn footer_extra_invalidation_top(shell: &SurfaceFooterShell<'_>) -> u16 {
    if shell.footer_viewport.has_frame {
        shell.footer_viewport.geometry.top
    } else {
        shell.footer_top_row_for_extra(shell.extra_input_rows())
    }
}

fn visible_footer_invalidation(
    reason: FrameInvalidationReason,
    top: u16,
    rows: u16,
) -> Result<Option<FrameInvalidationRange>, GeometryError> {
    if top == 0 || rows == 0 {
        return Err(GeometryError::InvalidFooterInvalidationGeometry);
    }
    if top > rows {
        return Ok(None);
    }
    Ok(Some(FrameInvalidationRange {
        reason,
        top,
        bottom: rows,
    }))
}

fn footer_extra_invalidation_reason(
    shell: &SurfaceFooterShell<'_>,
    update: FooterExtraUpdate,
) -> FrameInvalidationReason {
    if update.footer_extra < shell.extra_input_rows() {
        FrameInvalidationReason::ExternalClear
    } else {
        FrameInvalidationReason::ReservedGapClear
    }
}

fn append_visible_footer_invalidation(
    plan: &mut PaintPlan,
    reason: FrameInvalidationReason,
    top: u16,
    rows: u16,
) -> Result<(), GeometryError> {
    let Some(range) = visible_footer_invalidation(reason, top, rows)? else {
        return Ok(());
    };
    if reason == FrameInvalidationReason::ExternalClear && !paint_plan::invalidation_intersects_owned_band(*plan, range)
    {
        return Ok(());
    }
    plan.invalidation.append_or_collapse(range);
    Ok(())
}

// `SurfaceFooterError` already composes both cases (`InvalidFooterInvalidationGeometry` and the `Invalidation` variant wrapping `TranscriptRuntimeError`), so this reuses it instead of defining a narrower error just for this one call.
fn record_visible_external_clear_invalidation(
    shell: &mut SurfaceFooterShell<'_>,
    top: u16,
    rows: u16,
) -> Result<(), SurfaceFooterError> {
    let Some(range) = visible_footer_invalidation(FrameInvalidationReason::ExternalClear, top, rows)? else {
        return Ok(());
    };
    shell.record_frame_invalidation(range)
}

/// Appends invalidation caused by a measured footer-size change.
pub fn append_measured_footer_extra_invalidation(
    shell: &mut SurfaceFooterShell<'_>,
    plan: &mut PaintPlan,
    force_redraw: &mut bool,
    update: FooterExtraUpdate,
) -> Result<(), GeometryError> {
    let Some(change) = detect_footer_extra_change(shell, update) else {
        return Ok(());
    };
    append_visible_footer_invalidation(
        plan,
        footer_extra_invalidation_reason(shell, change.update),
        change.top,
        shell.layout().rows(),
    )?;
    plan.footer_clean_allowed = false;
    *force_redraw = true;
    Ok(())
}

/// Applies a reservation-time footer update and records its external clear.
pub fn apply_reservation_footer_extra_update(
    shell: &mut SurfaceFooterShell<'_>,
    force_redraw: &mut bool,
    update: FooterExtraUpdate,
) -> Result<bool, SurfaceFooterError> {
    let Some(change) = detect_footer_extra_change(shell, update) else {
        return Ok(false);
    };
    record_visible_external_clear_invalidation(shell, change.top, shell.layout().rows())?;
    apply_footer_extra_change(shell, force_redraw, change);
    Ok(true)
}

/// Resolves the invalidation required by a frame-time footer update.
pub fn frame_footer_extra_invalidation(
    shell: &SurfaceFooterShell<'_>,
    update: FooterExtraUpdate,
) -> Result<Option<FrameInvalidationRange>, GeometryError> {
    let Some(change) = detect_footer_extra_change(shell, update) else {
        return Ok(None);
    };
    visible_footer_invalidation(
        footer_extra_invalidation_reason(shell, change.update),
        change.top,
        shell.layout().rows(),
    )
}

/// Applies a frame-time footer update after its invalidation is captured.
pub fn apply_frame_footer_extra_update(
    shell: &mut SurfaceFooterShell<'_>,
    force_redraw: &mut bool,
    update: FooterExtraUpdate,
) -> bool {
    let Some(change) = detect_footer_extra_change(shell, update) else {
        return false;
    };
    apply_footer_extra_change(shell, force_redraw, change);
    true
}

/// Merges invalidations accumulated by an earlier frame attempt.
pub fn merge_attempt_invalidations(invalidations: FrameInvalidationSet, plan: &mut PaintPlan) {
    for range in invalidations.ranges() {
        merge_attempt_invalidation(&mut plan.invalidation, *range);
    }
    plan.footer_clean_allowed = plan.invalidation.is_empty();
}

/// Resolves all candidate invalidations without mutating shell state.
pub fn resolve_candidate_frame_invalidations(
    shell: &SurfaceFooterShell<'_>,
    plan: PaintPlan,
    footer_update: Option<FooterExtraUpdate>,
    attempt_invalidations: FrameInvalidationSet,
) -> Result<FrameInvalidationSet, GeometryError> {
    let mut candidate = plan;
    if let Some(update) = footer_update
        && let Some(change) = detect_footer_extra_change(shell, update)
    {
        append_visible_footer_invalidation(
            &mut candidate,
            footer_extra_invalidation_reason(shell, change.update),
            change.top,
            shell.layout().rows(),
        )?;
    }
    for range in attempt_invalidations.ranges() {
        merge_attempt_invalidation(&mut candidate.invalidation, *range);
    }
    Ok(candidate.invalidation)
}

fn merge_attempt_invalidation(
    invalidations: &mut FrameInvalidationSet,
    incoming: FrameInvalidationRange,
) -> Option<FrameInvalidationRange> {
    let mut merged = incoming;
    let mut consumed = [false; paint_plan::MAX_FRAME_INVALIDATION_RANGES];
    let mut overlapped = false;

    loop {
        let mut changed = false;
        for (index, existing) in invalidations.ranges().iter().copied().enumerate() {
            if consumed[index] || existing.bottom < merged.top || merged.bottom < existing.top {
                continue;
            }
            consumed[index] = true;
            overlapped = true;
            changed = true;
            merged.reason = paint_plan::more_severe_frame_invalidation(existing.reason, merged.reason);
            merged.top = merged.top.min(existing.top);
            merged.bottom = merged.bottom.max(existing.bottom);
        }
        if !changed {
            break;
        }
    }

    let mut next = FrameInvalidationSet::empty();
    for (index, existing) in invalidations.ranges().iter().copied().enumerate() {
        if !consumed[index] {
            next.append_or_collapse(existing);
        }
    }
    let collapsed = next.append_or_collapse(merged);
    *invalidations = next;
    collapsed.or(overlapped.then_some(merged))
}

#[cfg(test)]
mod tests;
