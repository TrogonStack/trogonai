//! Stable transcript retention across terminal frames.

use thiserror::Error;
use trogonai_harness_terminal::engine::Grid;

use crate::activity_overlay::ActivityPlacement;
use crate::frame_cell_match::grid_surface_cells_equal;
use crate::frame_layout::CommittedLayoutSnapshot;
use crate::frame_scroll_plan::FrameScrollPlan;
use crate::frame_surface::FrameSurface;
use crate::frame_types::FrameRect;
use crate::paint_plan::{FrameBand, FrameInvalidationReason, FrameInvalidationSet, PaintPlan};
use crate::terminal_diff::PreparedTerminalMovement;

/// Transcript rows retained from an authoritative terminal shadow.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetainedTranscriptBody {
    /// Source rows retained in the target frame.
    pub source_area: FrameRect,
    /// Last source row containing transcript content, or zero when empty.
    pub occupied_last_row: u16,
}

/// Whether a frame paints or retains its transcript body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptBodyDisposition {
    /// Paint the transcript body.
    Paint,
    /// Retain transcript rows from the prior frame.
    Retain(RetainedTranscriptBody),
}

/// Inputs used to decide whether committed transcript rows remain stable.
#[derive(Clone, Copy, Debug)]
pub struct StableRetainCandidate<'a> {
    /// Whether the full-transcript presentation is active.
    pub full_transcript_active: bool,
    /// Layout identifier associated with the committed transcript.
    pub committed_layout_id: u64,
    /// Committed transcript bytes.
    pub committed_flow: &'a [u8],
    /// Last committed row containing transcript content.
    pub committed_occupied_last_row: u16,
    /// Layout associated with the source terminal shadow.
    pub source_layout: CommittedLayoutSnapshot,
    /// Transcript bytes associated with the source terminal shadow.
    pub source_bytes: &'a [u8],
    /// Layout targeted by the next frame.
    pub target_layout: CommittedLayoutSnapshot,
    /// Planned terminal scrolling before the next frame.
    pub scroll_plan: FrameScrollPlan,
    /// Whether a destructive invalidation intersects the transcript.
    pub destructive_invalidation: bool,
    /// Whether activity overlays transcript rows.
    pub activity_overlay_active: bool,
}

/// Returns stable committed transcript rows that can be retained.
#[must_use]
pub fn stable_retained_transcript_body(candidate: StableRetainCandidate<'_>) -> Option<RetainedTranscriptBody> {
    if !candidate_has_stable_source(candidate) {
        return None;
    }
    retained_candidate_body(candidate)
}

fn candidate_has_stable_source(candidate: StableRetainCandidate<'_>) -> bool {
    if candidate.full_transcript_active {
        return false;
    }
    if candidate.committed_layout_id != candidate.source_layout.layout_id {
        return false;
    }
    candidate.source_bytes == candidate.committed_flow
}

fn retained_candidate_body(candidate: StableRetainCandidate<'_>) -> Option<RetainedTranscriptBody> {
    if candidate.scroll_plan.terminal_scroll_rows != 0 {
        return None;
    }
    if !same_terminal_geometry(candidate.source_layout, candidate.target_layout) {
        return None;
    }
    let retained = retained_body_for_target(
        candidate.source_layout.transcript_area,
        candidate.target_layout.transcript_area,
        candidate.committed_occupied_last_row,
    )?;
    if candidate.destructive_invalidation || candidate.activity_overlay_active {
        return None;
    }
    Some(retained)
}

fn same_terminal_geometry(source: CommittedLayoutSnapshot, target: CommittedLayoutSnapshot) -> bool {
    source.terminal_rows == target.terminal_rows && source.terminal_cols == target.terminal_cols
}

/// Returns whether a non-band-change invalidation intersects transcript rows.
#[must_use]
pub fn transcript_area_has_destructive_invalidation(area: FrameRect, invalidation: FrameInvalidationSet) -> bool {
    if area.is_empty() {
        return false;
    }
    invalidation.ranges().iter().any(|range| {
        range.reason != FrameInvalidationReason::OwnedBandChange && range.top <= area.bottom && range.bottom >= area.top
    })
}

/// A retained transcript body conflicts with the prepared frame.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum FrameRetentionError {
    /// Retained rows disagree with paint, movement, or invalidation state.
    #[error("invalid retained transcript body")]
    InvalidRetainedTranscriptBody,
}

/// Validates retained transcript rows against a paint and movement plan.
pub fn validate(
    plan: PaintPlan,
    body_is_transcript: bool,
    movement: &PreparedTerminalMovement,
    retained: RetainedTranscriptBody,
) -> Result<(), FrameRetentionError> {
    if !retained_body_matches_plan(plan, body_is_transcript, retained)
        || !movement_keeps_retained_grid(movement)
        || plan_blocks_retained_transcript(plan, retained.source_area)
    {
        return Err(FrameRetentionError::InvalidRetainedTranscriptBody);
    }
    Ok(())
}

fn retained_body_matches_plan(plan: PaintPlan, body_is_transcript: bool, retained: RetainedTranscriptBody) -> bool {
    body_is_transcript
        && source_area_fits_target(retained.source_area, rect_from_band(plan.transcript_band))
        && occupied_row_inside_source_area(retained.source_area, retained.occupied_last_row)
}

fn retained_body_for_target(
    source_area: FrameRect,
    target_area: FrameRect,
    occupied_last_row: u16,
) -> Option<RetainedTranscriptBody> {
    if !source_area_fits_target(source_area, target_area)
        || !occupied_row_does_not_overrun_retained_grid(source_area, target_area, occupied_last_row)
    {
        return None;
    }
    Some(RetainedTranscriptBody {
        source_area,
        occupied_last_row,
    })
}

fn source_area_fits_target(source_area: FrameRect, target_area: FrameRect) -> bool {
    !source_area.is_empty() && target_area.top == source_area.top && target_area.bottom >= source_area.bottom
}

fn occupied_row_does_not_overrun_retained_grid(
    source_area: FrameRect,
    target_area: FrameRect,
    occupied_last_row: u16,
) -> bool {
    occupied_last_row <= source_area.bottom && occupied_last_row <= target_area.bottom
}

fn occupied_row_inside_source_area(source_area: FrameRect, occupied_last_row: u16) -> bool {
    occupied_last_row == 0 || source_area.contains_row(occupied_last_row)
}

fn movement_keeps_retained_grid(movement: &PreparedTerminalMovement) -> bool {
    movement.source_rows == movement.target_rows
        && movement.source_cols == movement.target_cols
        && !movement.segments.document_append.has_bytes()
        && !movement.segments.alignment_scroll.has_bytes()
        && movement.segments.terminal_transition.start == 0
        && movement.segments.terminal_transition.end == movement.bytes.len()
        && movement.scroll_rows.planned_scroll_rows == 0
}

fn plan_blocks_retained_transcript(plan: PaintPlan, area: FrameRect) -> bool {
    matches!(plan.activity, ActivityPlacement::OverlayEntry(_))
        || transcript_area_has_destructive_invalidation(area, plan.invalidation)
}

const fn rect_from_band(band: FrameBand) -> FrameRect {
    FrameRect {
        top: band.top,
        bottom: band.bottom,
    }
}

/// Counts semantically changed cells within retained rows.
#[must_use]
pub fn count_surface_changes(baseline: &Grid, surface: &FrameSurface, area: FrameRect) -> usize {
    if area.is_empty() {
        return 0;
    }
    let mut changed = 0;
    for row in area.top..=area.bottom {
        for col in 1..=surface.plan.layout.cols() {
            let Some(previous) = baseline.cell_at(row, col) else {
                continue;
            };
            let Some(next) = surface.cell_at(row, col) else {
                continue;
            };
            if !grid_surface_cells_equal(baseline, previous, surface, next) {
                changed += 1;
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests;
