use super::*;

#[test]
fn merge_prefers_preserved_release_above_inline_advancement() {
    let plan = merge(10, 5, 3, 1);

    assert_eq!(5, plan.prior_owned_top);
    assert_eq!(3, plan.requested_release_rows);
    assert_eq!(1, plan.requested_inline_advance_rows);
    assert_eq!(4, plan.preserved_release_rows);
    assert_eq!(4, plan.terminal_scroll_rows);
    assert_eq!(1, plan.remaining_inline_advance_rows);
    assert_eq!(1, plan.post_scroll_owned_top);
    assert_eq!(Ok(()), plan.validate(10));
}

#[test]
fn none_uses_the_canonical_merge_path() {
    assert_eq!(merge(10, 99, 0, 0), FrameScrollPlan::none(10, 99));
    assert_eq!(merge(0, 5, 0, 0), FrameScrollPlan::none(0, 5));
}

#[test]
fn merge_keeps_equal_preserved_and_inline_advancement_counts() {
    let plan = merge(10, 5, 2, 2);

    assert_eq!(4, plan.preserved_release_rows);
    assert_eq!(4, plan.terminal_scroll_rows);
    assert_eq!(2, plan.remaining_inline_advance_rows);
    assert_eq!(1, plan.post_scroll_owned_top);
    assert_eq!(Ok(()), plan.validate(10));
}

#[test]
fn merge_adds_preserved_release_and_inline_advancement() {
    let plan = merge(10, 5, 1, 3);

    assert_eq!(1, plan.requested_release_rows);
    assert_eq!(4, plan.preserved_release_rows);
    assert_eq!(4, plan.terminal_scroll_rows);
    assert_eq!(3, plan.remaining_inline_advance_rows);
    assert_eq!(1, plan.post_scroll_owned_top);
    assert_eq!(Ok(()), plan.validate(10));
}

#[test]
fn merge_advances_inline_history_after_row_one_is_owned() {
    let plan = merge(10, 1, 0, 3);

    assert_eq!(0, plan.preserved_release_rows);
    assert_eq!(3, plan.terminal_scroll_rows);
    assert_eq!(1, plan.post_scroll_owned_top);
    assert_eq!(Ok(()), plan.validate(10));
}

#[test]
fn merge_does_not_clamp_document_movement_to_terminal_height() {
    let plan = merge(4, 1, 0, 7);

    assert_eq!(7, plan.terminal_scroll_rows);
    assert_eq!(0, plan.remaining_inline_advance_rows);
    assert_eq!(1, plan.post_scroll_owned_top);
    assert_eq!(Ok(()), plan.validate(4));
}

#[test]
fn document_append_validates_geometry_and_clamps_start_column() {
    let default_append = FrameDocumentAppend::default();
    assert!(default_append.is_empty());
    assert_eq!(1, default_append.start_row);
    assert_eq!(1, default_append.start_col);
    assert_eq!(FrameDocumentAppendClear::Remainder, default_append.clear);
    assert!(!default_append.reset_replay);

    let append = FrameDocumentAppend {
        bytes: b"row\r\n".to_vec(),
        start_row: 4,
        start_col: 99,
        ..Default::default()
    };

    assert_eq!(Ok(8), append.validated_start_col(8, 4));
    assert_eq!(
        Ok(1),
        FrameDocumentAppend {
            start_row: 4,
            start_col: 0,
            ..Default::default()
        }
        .validated_start_col(8, 4)
    );
    assert_eq!(
        Err(FrameScrollPlanError::InvalidFrameScrollPlan),
        FrameDocumentAppend {
            start_row: 5,
            start_col: 1,
            ..Default::default()
        }
        .validated_start_col(8, 4)
    );
    assert_eq!(
        Err(FrameScrollPlanError::InvalidFrameScrollPlan),
        append.validated_start_col(0, 4)
    );
    assert_eq!(
        Ok(Some(4)),
        FrameDocumentAppend {
            start_row: 3,
            clear: FrameDocumentAppendClear::Rows(2),
            ..Default::default()
        }
        .validated_clear_bottom(4)
    );
    assert_eq!(
        Ok(Some(4)),
        FrameDocumentAppend {
            start_row: 3,
            clear: FrameDocumentAppendClear::Rows(3),
            ..Default::default()
        }
        .validated_clear_bottom(4)
    );
    assert_eq!(
        Err(FrameScrollPlanError::InvalidFrameScrollPlan),
        FrameDocumentAppend {
            start_row: 3,
            clear: FrameDocumentAppendClear::Rows(0),
            ..Default::default()
        }
        .validated_clear_bottom(4)
    );
}

#[test]
fn document_append_clear_bottom_accepts_the_last_u16_row() {
    assert_eq!(
        Ok(Some(u16::MAX)),
        FrameDocumentAppend {
            start_row: u16::MAX,
            clear: FrameDocumentAppendClear::Rows(1),
            ..Default::default()
        }
        .validated_clear_bottom(u16::MAX)
    );
}

#[test]
fn merge_chunks_inline_advancement_above_the_u16_terminal_movement_limit() {
    let requested_rows = 100_000;
    let plan = merge(24, 1, 0, requested_rows);

    assert_eq!(requested_rows, plan.requested_inline_advance_rows);
    assert_eq!(u16::MAX, plan.terminal_scroll_rows);
    assert_eq!(requested_rows - u32::from(u16::MAX), plan.remaining_inline_advance_rows);
    assert_eq!(
        u32::from(u16::MAX),
        plan.accepted_inline_rows(plan.terminal_scroll_rows)
    );
    assert_eq!(Ok(()), plan.validate(24));
}

#[test]
fn merge_caps_maximum_inline_advancement_without_preclamp_overflow() {
    let plan = merge(10, 5, 3, u32::MAX);

    assert_eq!(u16::MAX, plan.terminal_scroll_rows);
    assert_eq!(u32::MAX - u32::from(u16::MAX - 4), plan.remaining_inline_advance_rows);
}

#[test]
fn merge_preserves_inline_debt_for_a_zero_height_terminal() {
    let plan = merge(0, 5, 0, 7);

    assert_eq!(0, plan.prior_owned_top);
    assert_eq!(0, plan.terminal_scroll_rows);
    assert_eq!(7, plan.remaining_inline_advance_rows);
    assert_eq!(0, plan.post_scroll_owned_top);
    assert_eq!(Ok(()), plan.validate(0));
}

#[test]
fn merge_saturates_zero_and_one_based_ownership_boundaries() {
    let zero = merge(10, 0, 99, 0);
    let above_height = merge(10, 99, 99, 0);

    assert_eq!(1, zero.prior_owned_top);
    assert_eq!(0, zero.requested_release_rows);
    assert_eq!(1, zero.post_scroll_owned_top);
    assert_eq!(Ok(()), zero.validate(10));

    assert_eq!(10, above_height.prior_owned_top);
    assert_eq!(9, above_height.requested_release_rows);
    assert_eq!(1, above_height.post_scroll_owned_top);
    assert_eq!(Ok(()), above_height.validate(10));
}

#[test]
fn accepted_rows_acknowledge_release_before_inline_advancement() {
    let plan = merge(10, 5, 3, 4);

    assert_eq!(
        AcceptedScrollRows {
            preserved_release_rows: 2,
            inline_advance_rows: 0,
        },
        plan.accepted_rows(2)
    );
    assert_eq!(
        AcceptedScrollRows {
            preserved_release_rows: 4,
            inline_advance_rows: 1,
        },
        plan.accepted_rows(5)
    );

    let commit = plan.commit(99);
    assert_eq!(7, commit.planned_terminal_scroll_rows);
    assert_eq!(7, commit.accepted_terminal_scroll_rows);
    assert_eq!(92, commit.unplanned_terminal_scroll_rows);
    assert!(!commit.complete());
}

#[test]
fn unplanned_physical_rows_do_not_complete_the_scroll_ledger() {
    let plan = merge(10, 5, 3, 4);
    let commit = plan.commit(plan.terminal_scroll_rows + 1);

    assert_eq!(1, commit.unplanned_terminal_scroll_rows);
    assert!(!commit.complete());
}

#[test]
fn accepted_rows_cap_physical_movement_at_planned_scroll_rows() {
    let idle = merge(10, 5, 0, 0);
    let commit = idle.commit(4);

    assert_eq!(4, commit.physical_terminal_scroll_rows);
    assert_eq!(0, commit.planned_terminal_scroll_rows);
    assert_eq!(0, commit.expected_terminal_scroll_rows);
    assert_eq!(0, commit.accepted_terminal_scroll_rows);
    assert_eq!(4, commit.unplanned_terminal_scroll_rows);
    assert_eq!(
        AcceptedScrollRows {
            preserved_release_rows: 0,
            inline_advance_rows: 0,
        },
        commit.accepted_rows
    );
    assert!(!commit.complete());
}

#[test]
fn expected_physical_movement_can_complete_without_inline_advancement() {
    let plan = merge(10, 1, 0, 0);
    let commit = plan.commit_with_expected_rows(3, 3);

    assert_eq!(0, commit.accepted_terminal_scroll_rows);
    assert!(commit.complete());
}

#[test]
fn inline_movement_consumes_preserved_prefix_before_transcript_advancement() {
    let plan = merge(10, 6, 0, 3);

    assert_eq!(0, plan.requested_release_rows);
    assert_eq!(3, plan.terminal_scroll_rows);
    assert_eq!(3, plan.preserved_release_rows);
    assert_eq!(3, plan.remaining_inline_advance_rows);
    assert_eq!(3, plan.post_scroll_owned_top);
    assert_eq!(
        AcceptedScrollRows {
            preserved_release_rows: 2,
            inline_advance_rows: 0,
        },
        plan.accepted_rows(2)
    );
    assert_eq!(
        AcceptedScrollRows {
            preserved_release_rows: 3,
            inline_advance_rows: 0,
        },
        plan.accepted_rows(plan.terminal_scroll_rows)
    );
}

#[test]
fn terminal_movement_rows_resolve_append_materialization_and_alignment() {
    assert_eq!(
        Ok(TerminalMovementRows {
            planned_scroll_rows: 5,
            materialized_scroll_rows: 2,
            alignment_scroll_rows: 3,
            expected_scroll_rows: 5,
        }),
        TerminalMovementRows::resolve(5, 2, false)
    );
    assert_eq!(
        Err(FrameScrollPlanError::InvalidFrameScrollPlan),
        TerminalMovementRows::resolve(1, 2, false)
    );
    assert_eq!(
        Ok(TerminalMovementRows {
            planned_scroll_rows: 0,
            materialized_scroll_rows: 4,
            alignment_scroll_rows: 0,
            expected_scroll_rows: 4,
        }),
        TerminalMovementRows::resolve(0, 4, true)
    );
}

#[test]
fn validate_rejects_requested_release_above_the_owned_prefix() {
    let plan = FrameScrollPlan {
        prior_owned_top: 2,
        requested_release_rows: 2,
        requested_inline_advance_rows: 0,
        preserved_release_rows: 1,
        terminal_scroll_rows: 1,
        remaining_inline_advance_rows: 0,
        post_scroll_owned_top: 1,
    };

    assert_eq!(Err(FrameScrollPlanError::InvalidFrameScrollPlan), plan.validate(10));
}

#[test]
fn validate_rejects_prior_ownership_above_terminal_height() {
    let plan = FrameScrollPlan {
        prior_owned_top: 11,
        requested_release_rows: 1,
        requested_inline_advance_rows: 0,
        preserved_release_rows: 1,
        terminal_scroll_rows: 1,
        remaining_inline_advance_rows: 0,
        post_scroll_owned_top: 10,
    };

    assert_eq!(Err(FrameScrollPlanError::InvalidFrameScrollPlan), plan.validate(10));
}

#[test]
fn validate_rejects_noncanonical_terminal_movement_rows() {
    let mut plan = merge(10, 5, 2, 3);
    plan.terminal_scroll_rows = 4;

    assert_eq!(Err(FrameScrollPlanError::InvalidFrameScrollPlan), plan.validate(10));
}

#[test]
fn validate_rejects_noncanonical_preserved_release_rows() {
    let mut plan = merge(10, 5, 2, 3);
    plan.preserved_release_rows = 3;

    assert_eq!(Err(FrameScrollPlanError::InvalidFrameScrollPlan), plan.validate(10));
}

#[test]
fn validate_rejects_noncanonical_remaining_inline_debt() {
    let mut plan = merge(10, 5, 2, 3);
    plan.remaining_inline_advance_rows = 1;

    assert_eq!(Err(FrameScrollPlanError::InvalidFrameScrollPlan), plan.validate(10));
}

#[test]
fn validate_rejects_noncanonical_post_scroll_ownership() {
    let mut plan = merge(10, 5, 2, 3);
    plan.post_scroll_owned_top = 2;

    assert_eq!(Err(FrameScrollPlanError::InvalidFrameScrollPlan), plan.validate(10));
}

#[test]
fn validate_accepts_a_canonical_merged_plan() {
    assert_eq!(Ok(()), merge(10, 5, 2, 3).validate(10));
}
