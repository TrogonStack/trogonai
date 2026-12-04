use super::{FooterRows, Input, reserved_base_rows, resolve};

fn input() -> Input {
    Input {
        footer_top_for_extra: 0,
        terminal_rows: 0,
        activity_offset: 0,
        extra_input_rows: 0,
        input_extra: 0,
        input_visible: true,
        composer_top_chrome_rows: 1,
        picker_rows: 0,
        banner_active: false,
        banner_rows: 0,
        allocated_rows: None,
    }
}

#[test]
fn footer_rows_anchor_to_transcript_cursor() {
    let rows = resolve(Input {
        footer_top_for_extra: 8,
        terminal_rows: 24,
        ..input()
    });
    assert_eq!(rows.top, 8);
    assert_eq!(rows.top_divider, 8);
    assert_eq!(rows.input_base, 9);
    assert_eq!(rows.picker_divider, 10);
    assert_eq!(rows.bottom_divider, 10);
    assert_eq!(rows.hint, 11);
}

#[test]
fn footer_rows_clamp_near_window_bottom() {
    let rows = resolve(Input {
        footer_top_for_extra: 19,
        terminal_rows: 24,
        extra_input_rows: 2,
        input_extra: 2,
        ..input()
    });
    assert_eq!(rows.top, 19);
    assert_eq!(rows.top_divider, 19);
    assert_eq!(rows.input_base, 22);
    assert_eq!(rows.picker_divider, 23);
    assert_eq!(rows.bottom_divider, 23);
    assert_eq!(rows.hint, 24);
}

#[test]
fn footer_rows_reserve_vertical_picker_block_below_input() {
    let rows = resolve(Input {
        footer_top_for_extra: 17,
        terminal_rows: 24,
        extra_input_rows: 4,
        picker_rows: 3,
        ..input()
    });
    assert_eq!(rows.top, 17);
    assert_eq!(rows.top_divider, 17);
    assert_eq!(rows.input_base, 18);
    assert_eq!(rows.picker_divider, 19);
    assert_eq!(rows.picker_start, 20);
    assert_eq!(rows.bottom_divider, 23);
    assert_eq!(rows.hint, 24);
}

#[test]
fn footer_rows_collapse_visible_tint_top_chrome() {
    let rows = resolve(Input {
        footer_top_for_extra: 20,
        terminal_rows: 24,
        composer_top_chrome_rows: 0,
        ..input()
    });
    assert_eq!(rows.top, 20);
    assert_eq!(rows.top_divider, 20);
    assert_eq!(rows.input_base, 20);
    assert_eq!(rows.bottom_divider, 21);
    assert_eq!(rows.hint, 22);
    assert_eq!(rows.total_rows, 3);
    assert_eq!(rows.composer_top_chrome_rows, 0);
}

#[test]
fn footer_rows_keep_tint_multiline_and_picker_offsets_coherent() {
    let rows = resolve(Input {
        footer_top_for_extra: 18,
        terminal_rows: 24,
        extra_input_rows: 5,
        input_extra: 1,
        composer_top_chrome_rows: 0,
        picker_rows: 3,
        ..input()
    });
    assert_eq!(rows.top, 17);
    assert_eq!(rows.top_divider, 17);
    assert_eq!(rows.input_base, 18);
    assert_eq!(rows.picker_divider, 19);
    assert_eq!(rows.picker_start, 20);
    assert_eq!(rows.bottom_divider, 23);
    assert_eq!(rows.hint, 24);
}

#[test]
fn footer_rows_keep_tint_queued_banner_above_input() {
    let rows = resolve(Input {
        footer_top_for_extra: 20,
        terminal_rows: 24,
        extra_input_rows: 1,
        composer_top_chrome_rows: 0,
        banner_active: true,
        banner_rows: 1,
        ..input()
    });
    assert_eq!(rows.top, 20);
    assert_eq!(rows.banner, 20);
    assert_eq!(rows.top_divider, 21);
    assert_eq!(rows.input_base, 21);
    assert_eq!(rows.bottom_divider, 22);
    assert_eq!(rows.hint, 23);
}

#[test]
fn footer_rows_can_replace_input_row_with_picker_panel() {
    let rows = resolve(Input {
        footer_top_for_extra: 17,
        terminal_rows: 24,
        extra_input_rows: 7,
        input_visible: false,
        composer_top_chrome_rows: 0,
        picker_rows: 7,
        ..input()
    });
    assert_eq!(rows.top, 14);
    assert_eq!(rows.top_divider, 14);
    assert_eq!(rows.input_base, 14);
    assert_eq!(rows.picker_divider, 14);
    assert_eq!(rows.picker_start, 15);
    assert_eq!(rows.bottom_divider, 22);
    assert_eq!(rows.hint, 23);
}

#[test]
fn footer_rows_reserve_a_banner_row_when_queued_prompt_is_active() {
    let rows = resolve(Input {
        footer_top_for_extra: 8,
        terminal_rows: 24,
        extra_input_rows: 1,
        banner_active: true,
        ..input()
    });
    assert_eq!(rows.top, 8);
    assert_eq!(rows.banner, 8);
    assert!(rows.banner_active);
    assert_eq!(rows.top_divider, 9);
    assert_eq!(rows.input_base, 10);
    assert_eq!(rows.bottom_divider, 11);
    assert_eq!(rows.hint, 12);
}

#[test]
fn footer_rows_reserve_explicit_multi_row_banner() {
    let rows = resolve(Input {
        footer_top_for_extra: 8,
        terminal_rows: 24,
        extra_input_rows: 6,
        banner_active: true,
        banner_rows: 6,
        ..input()
    });
    assert_eq!(rows.top, 8);
    assert_eq!(rows.banner, 8);
    assert!(rows.banner_active);
    assert_eq!(rows.banner_rows, 6);
    assert_eq!(rows.top_divider, 14);
    assert_eq!(rows.input_base, 15);
    assert_eq!(rows.bottom_divider, 16);
    assert_eq!(rows.hint, 17);
}

#[test]
fn reserved_base_rows_saturate_the_visible_composer_chrome() {
    assert_eq!(reserved_base_rows(true, u16::MAX), u16::MAX);
    assert_eq!(reserved_base_rows(false, u16::MAX), 3);
}

#[test]
fn footer_rows_preserve_zero_cursor_and_single_allocated_row() {
    let zero_rows = resolve(input());
    assert_eq!(zero_rows.top, 0);
    assert_eq!(zero_rows.total_rows, 4);

    let one_row = resolve(Input {
        terminal_rows: 1,
        allocated_rows: Some(u16::MAX),
        ..input()
    });
    assert_eq!(
        one_row,
        FooterRows {
            top: 1,
            top_divider: 1,
            banner: 1,
            banner_active: false,
            banner_rows: 0,
            input_base: 1,
            picker_divider: 1,
            picker_start: 1,
            bottom_divider: 1,
            hint: 1,
            total_rows: 1,
            composer_top_chrome_rows: 1,
        }
    );
}

#[test]
fn footer_rows_saturate_intermediate_additions_at_u16_max() {
    let rows = resolve(Input {
        footer_top_for_extra: u16::MAX,
        terminal_rows: u16::MAX,
        activity_offset: u16::MAX,
        extra_input_rows: u16::MAX,
        input_extra: u16::MAX,
        composer_top_chrome_rows: u16::MAX,
        picker_rows: u16::MAX,
        banner_active: true,
        banner_rows: u16::MAX,
        ..input()
    });

    assert_eq!(rows.top, 1);
    assert_eq!(rows.top_divider, u16::MAX);
    assert_eq!(rows.input_base, u16::MAX);
    assert_eq!(rows.picker_divider, u16::MAX);
    assert_eq!(rows.picker_start, u16::MAX);
    assert_eq!(rows.bottom_divider, u16::MAX);
    assert_eq!(rows.hint, u16::MAX);
    assert_eq!(rows.total_rows, u16::MAX);
}

#[test]
fn allocated_footer_clips_banner_and_preserves_picker_band_geometry() {
    let rows = resolve(Input {
        footer_top_for_extra: 10,
        terminal_rows: 24,
        input_visible: false,
        picker_rows: 3,
        banner_active: true,
        banner_rows: 10,
        allocated_rows: Some(5),
        ..input()
    });

    assert_eq!(rows.top, 10);
    assert_eq!(rows.top_divider, 14);
    assert_eq!(rows.banner_rows, 4);
    assert_eq!(rows.picker_start, 14);
    assert_eq!(rows.bottom_divider, 14);
    assert_eq!(rows.hint, 14);
    assert_eq!(rows.total_rows, 5);

    let rows = resolve(Input {
        footer_top_for_extra: 10,
        terminal_rows: 24,
        banner_rows: 2,
        allocated_rows: Some(7),
        ..input()
    });
    assert_eq!(rows.top_divider, 12);
    assert_eq!(rows.picker_start, 13);
    assert_eq!(rows.bottom_divider, 15);
    assert_eq!(rows.hint, 16);
}

#[test]
fn allocated_footer_with_zero_terminal_rows_stays_in_one_based_space() {
    let rows = resolve(Input {
        allocated_rows: Some(u16::MAX),
        ..input()
    });

    assert_eq!(rows.top, 1);
    assert_eq!(rows.top_divider, 1);
    assert_eq!(rows.bottom_divider, 1);
    assert_eq!(rows.total_rows, 1);
}

#[test]
fn allocated_footer_at_maximum_row_with_one_row_does_not_wrap() {
    let rows = resolve(Input {
        footer_top_for_extra: u16::MAX,
        terminal_rows: u16::MAX,
        allocated_rows: Some(1),
        ..input()
    });

    assert_eq!(rows.top, u16::MAX);
    assert_eq!(rows.top_divider, u16::MAX);
    assert_eq!(rows.picker_start, u16::MAX);
    assert_eq!(rows.bottom_divider, u16::MAX);
    assert_eq!(rows.hint, u16::MAX);
}
