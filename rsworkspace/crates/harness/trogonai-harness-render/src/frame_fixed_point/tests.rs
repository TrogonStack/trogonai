use std::convert::Infallible;

use trogonai_harness_types::Layout;

use super::*;
use crate::frame_layout::{
    ActivityState, BodyMode, CommittedLayoutSnapshot, FooterMeasurement, FramePlacementPolicy, PromptTurnReservation,
    TranscriptFlowPreview,
};
use crate::frame_types::FrameRect;

#[derive(Default)]
struct FixedPointTestContext {
    inline_advance_rows: u32,
    prepared_occupied_rows: Option<u16>,
    resolved_occupied_rows: Option<u16>,
    candidate_tops: Vec<u16>,
    candidate_transcript_rows: Vec<u16>,
    resolved_inline_rows: Vec<u32>,
}

impl FixedPointTestContext {
    fn prepare_candidate(&mut self, layout: FrameLayout) -> Result<CandidatePreparation, Infallible> {
        self.candidate_tops.push(layout.owned_top);
        self.candidate_transcript_rows.push(layout.transcript_area.height());
        Ok(CandidatePreparation {
            inline_advance_rows: self.inline_advance_rows,
            occupied_transcript_rows: self
                .prepared_occupied_rows
                .unwrap_or_else(|| layout.transcript_area.height()),
        })
    }

    fn resolve_candidate(
        &mut self,
        layout: FrameLayout,
        scroll_plan: FrameScrollPlan,
    ) -> Result<CandidateResolution, Infallible> {
        self.resolved_inline_rows
            .push(scroll_plan.requested_inline_advance_rows);
        Ok(CandidateResolution {
            occupied_transcript_rows: self
                .resolved_occupied_rows
                .unwrap_or_else(|| layout.transcript_area.height()),
        })
    }
}

fn fixed_point_test_input(
    terminal_rows: u16,
    owned_top: u16,
    transcript_rows: u16,
    footer_rows: u16,
    body_mode: BodyMode,
) -> SolveInput {
    SolveInput {
        terminal: Layout::from_geometry(
            terminal_rows,
            80,
            terminal_rows.saturating_sub(4),
            terminal_rows.saturating_sub(3),
            terminal_rows.saturating_sub(2),
            terminal_rows.saturating_sub(1),
            terminal_rows,
        ),
        owned_top,
        footer: FooterMeasurement {
            natural_rows: footer_rows,
            min_rows: footer_rows,
            max_rows: footer_rows,
            ..FooterMeasurement::default()
        },
        transcript: TranscriptFlowPreview {
            natural_visual_rows: transcript_rows,
            ..TranscriptFlowPreview::default()
        },
        activity: ActivityState::None,
        prompt_turn: PromptTurnReservation::default(),
        body_mode,
        prior: CommittedLayoutSnapshot::default(),
        placement_policy: FramePlacementPolicy::CompactUntilFull,
    }
}

fn solve_fixed_point_for_test(
    context: &mut FixedPointTestContext,
    input: SolveInput,
) -> Result<FramePlan, FrameFixedPointError<Infallible>> {
    let context = std::cell::RefCell::new(context);
    solve(
        input,
        |candidate| context.borrow_mut().prepare_candidate(candidate),
        |candidate, scroll_plan| context.borrow_mut().resolve_candidate(candidate, scroll_plan),
    )
}

#[test]
fn footer_only_growth_releases_preserved_rows() {
    let mut context = FixedPointTestContext::default();
    let fixed_point =
        solve_fixed_point_for_test(&mut context, fixed_point_test_input(12, 8, 0, 6, BodyMode::Transcript)).unwrap();

    assert_eq!(1, fixed_point.iterations);
    assert_eq!(7, fixed_point.layout.owned_top);
    assert_eq!(1, fixed_point.scroll_plan.preserved_release_rows);
    assert_eq!(0, fixed_point.scroll_plan.requested_inline_advance_rows);
}

#[test]
fn preserved_rows_are_released_before_inline_advancement() {
    let mut context = FixedPointTestContext {
        inline_advance_rows: 3,
        ..FixedPointTestContext::default()
    };
    let fixed_point =
        solve_fixed_point_for_test(&mut context, fixed_point_test_input(12, 5, 1, 3, BodyMode::Transcript)).unwrap();

    assert_eq!(3, fixed_point.iterations);
    assert_eq!(&[5, 2, 1], context.candidate_tops.as_slice());
    assert_eq!(1, fixed_point.layout.owned_top);
    assert_eq!(7, fixed_point.scroll_plan.terminal_scroll_rows);
}

#[test]
fn same_owner_prepared_projection_compacts() {
    let mut context = FixedPointTestContext {
        prepared_occupied_rows: Some(9),
        ..FixedPointTestContext::default()
    };
    let fixed_point =
        solve_fixed_point_for_test(&mut context, fixed_point_test_input(20, 1, 15, 4, BodyMode::Transcript)).unwrap();

    assert_eq!(2, fixed_point.iterations);
    assert_eq!(&[1, 1], context.candidate_tops.as_slice());
    assert_eq!(&[15, 9], context.candidate_transcript_rows.as_slice());
    assert_eq!(FrameRect { top: 1, bottom: 9 }, fixed_point.layout.transcript_area);
    assert_eq!(10, fixed_point.layout.footer_area.top);
    assert_eq!(0, fixed_point.scroll_plan.requested_inline_advance_rows);
}

#[test]
fn final_extent_is_resolved_after_merging_scroll_plan() {
    let mut context = FixedPointTestContext {
        inline_advance_rows: 3,
        resolved_occupied_rows: Some(9),
        ..FixedPointTestContext::default()
    };
    let fixed_point =
        solve_fixed_point_for_test(&mut context, fixed_point_test_input(20, 1, 15, 4, BodyMode::Transcript)).unwrap();

    assert_eq!(2, fixed_point.iterations);
    assert_eq!(context.candidate_tops.len(), context.resolved_inline_rows.len());
    assert_eq!(&[3, 3], context.resolved_inline_rows.as_slice());
    assert_eq!(9, fixed_point.layout.transcript_area.height());
}

#[test]
fn prepared_extent_compacts_before_target_resolution() {
    let mut context = FixedPointTestContext {
        prepared_occupied_rows: Some(9),
        ..FixedPointTestContext::default()
    };
    let fixed_point =
        solve_fixed_point_for_test(&mut context, fixed_point_test_input(20, 1, 15, 4, BodyMode::Transcript)).unwrap();

    assert_eq!(2, fixed_point.iterations);
    assert_eq!(2, context.candidate_tops.len());
    assert_eq!(1, context.resolved_inline_rows.len());
    assert_eq!(&[15, 9], context.candidate_transcript_rows.as_slice());
}

#[test]
fn document_movement_may_exceed_terminal_height() {
    let mut context = FixedPointTestContext {
        inline_advance_rows: 7,
        ..FixedPointTestContext::default()
    };
    let fixed_point =
        solve_fixed_point_for_test(&mut context, fixed_point_test_input(4, 1, 1, 2, BodyMode::Transcript)).unwrap();

    assert_eq!(1, fixed_point.iterations);
    assert_eq!(7, fixed_point.scroll_plan.terminal_scroll_rows);
    assert_eq!(0, fixed_point.scroll_plan.remaining_inline_advance_rows);
}

#[test]
fn shared_footer_growth_paths_use_fixed_point_release() {
    for footer_rows in [6, 7, 8, 9, 10] {
        let mut context = FixedPointTestContext::default();
        let fixed_point = solve_fixed_point_for_test(
            &mut context,
            fixed_point_test_input(12, 8, 0, footer_rows, BodyMode::Transcript),
        )
        .unwrap();

        assert!(fixed_point.scroll_plan.preserved_release_rows > 0);
        assert_eq!(
            fixed_point.layout.owned_top,
            fixed_point.scroll_plan.post_scroll_owned_top
        );
    }
}

#[test]
fn subagent_growth_uses_fixed_point_release() {
    let mut context = FixedPointTestContext::default();
    let fixed_point = solve_fixed_point_for_test(
        &mut context,
        fixed_point_test_input(12, 8, 8, 4, BodyMode::SubagentPanel),
    )
    .unwrap();

    assert!(fixed_point.scroll_plan.preserved_release_rows > 0);
    assert_eq!(
        fixed_point.layout.owned_top,
        fixed_point.scroll_plan.post_scroll_owned_top
    );
}

#[test]
fn eager_row_one_path_never_requests_progressive_release() {
    let mut context = FixedPointTestContext::default();
    let fixed_point =
        solve_fixed_point_for_test(&mut context, fixed_point_test_input(12, 1, 12, 6, BodyMode::Transcript)).unwrap();

    assert_eq!(1, fixed_point.layout.owned_top);
    assert_eq!(0, fixed_point.scroll_plan.requested_release_rows);
    assert_eq!(0, fixed_point.scroll_plan.preserved_release_rows);
}
