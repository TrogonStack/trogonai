//! Resolve frame layout and scroll accounting to a stable fixed point.

use thiserror::Error;

use crate::frame_layout::{FrameLayout, SolveInput, solve_with_preserved_row_release};
use crate::frame_scroll_plan::{FrameScrollPlan, merge};

/// Measurements produced before resolving a candidate's final viewport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CandidatePreparation {
    /// Transcript-history rows that the candidate needs to advance.
    pub inline_advance_rows: u32,
    /// Transcript rows occupied by the prepared projection.
    pub occupied_transcript_rows: u16,
}

/// Measurements produced after applying a candidate's scroll plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CandidateResolution {
    /// Transcript rows occupied by the resolved projection.
    pub occupied_transcript_rows: u16,
}

/// Stable layout and scrolling decisions for one frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FramePlan {
    /// Stable frame geometry.
    pub layout: FrameLayout,
    /// Terminal movement associated with the stable geometry.
    pub scroll_plan: FrameScrollPlan,
    /// Number of candidates considered before reaching the fixed point.
    pub iterations: usize,
}

/// Failure while resolving a frame fixed point.
#[derive(Debug, Error)]
pub enum FrameFixedPointError<E> {
    /// Candidate preparation or resolution failed.
    #[error("{0}")]
    Candidate(#[source] E),
    /// A later candidate did not move monotonically toward a fixed point.
    #[error("invalid frame scroll plan")]
    InvalidFrameScrollPlan,
}

/// Re-solves layout until ownership and transcript extent agree with scrolling.
///
/// `prepare_candidate` may build candidate-specific projection state.
/// `resolve_candidate` then resolves its final occupied extent after the scroll
/// plan is known. A prepared projection that is already shorter than its
/// candidate area is applied immediately and resolved on the next iteration.
pub fn solve<E, P, R>(
    mut input: SolveInput,
    mut prepare_candidate: P,
    mut resolve_candidate: R,
) -> Result<FramePlan, FrameFixedPointError<E>>
where
    P: FnMut(FrameLayout) -> Result<CandidatePreparation, E>,
    R: FnMut(FrameLayout, FrameScrollPlan) -> Result<CandidateResolution, E>,
{
    let mut release_floor_rows = 0;
    let mut previous_candidate = None;
    let mut iteration = 0;

    loop {
        iteration += 1;
        let layout_release = solve_with_preserved_row_release(input, release_floor_rows);
        let candidate = layout_release.layout;

        if let Some((previous_owned_top, previous_transcript_rows)) = previous_candidate {
            let owner_released = candidate.owned_top < previous_owned_top;
            let extent_reduced = input.transcript.natural_visual_rows < previous_transcript_rows;
            if candidate.owned_top > previous_owned_top
                || input.transcript.natural_visual_rows > previous_transcript_rows
                || (!owner_released && !extent_reduced)
            {
                return Err(FrameFixedPointError::InvalidFrameScrollPlan);
            }
        }

        let preparation = prepare_candidate(candidate).map_err(FrameFixedPointError::Candidate)?;
        let scroll_plan = merge(
            input.terminal.rows(),
            input.owned_top,
            layout_release.released_rows,
            preparation.inline_advance_rows,
        );
        let prepared_projection_is_shorter = preparation.occupied_transcript_rows > 0
            && preparation.occupied_transcript_rows < candidate.transcript_area.height();
        let resolution = if prepared_projection_is_shorter {
            CandidateResolution {
                occupied_transcript_rows: preparation.occupied_transcript_rows,
            }
        } else {
            resolve_candidate(candidate, scroll_plan).map_err(FrameFixedPointError::Candidate)?
        };
        let projection_is_shorter = resolution.occupied_transcript_rows > 0
            && resolution.occupied_transcript_rows < candidate.transcript_area.height();

        if candidate.owned_top == scroll_plan.post_scroll_owned_top && !projection_is_shorter {
            return Ok(FramePlan {
                layout: candidate,
                scroll_plan,
                iterations: iteration,
            });
        }

        previous_candidate = Some((candidate.owned_top, input.transcript.natural_visual_rows));
        if projection_is_shorter {
            input.transcript.natural_visual_rows = resolution.occupied_transcript_rows;
        }
        release_floor_rows = scroll_plan.preserved_release_rows;
    }
}

#[cfg(test)]
mod tests;
