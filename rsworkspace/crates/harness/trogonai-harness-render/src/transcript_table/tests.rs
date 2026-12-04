use super::*;

fn texts<'a>(lines: &[CellLine<'a>]) -> Vec<&'a str> {
    lines.iter().map(|line| line.text).collect()
}

fn measure(natural: usize, word: usize) -> ColumnMeasure {
    ColumnMeasure { natural, word }
}

#[test]
fn short_columns_stay_whole_and_longer_text_gets_more_room() {
    let wide = [measure(1, 1), measure(20, 8), measure(30, 9)];
    assert_eq!(fit_column_widths(&wide, 70), Some(vec![1, 20, 30]));

    let measures = [measure(1, 1), measure(90, 24), measure(170, 14)];
    // Proportional shares are 31 and 58 of the 89 open cells.
    assert_eq!(fit_column_widths(&measures, 100), Some(vec![1, 31, 58]));
    // The proportional share of the second column is below its longest word.
    assert_eq!(fit_column_widths(&measures, 60), Some(vec![1, 24, 25]));
    // Whole words no longer fit, so both wrapped columns break words.
    assert_eq!(fit_column_widths(&measures, 30), Some(vec![1, 6, 13]));
    assert_eq!(fit_column_widths(&measures, 17), Some(vec![1, 3, 3]));
    assert_eq!(fit_column_widths(&measures, 16), None);
}

#[test]
fn a_cell_breaks_at_the_column_edge_and_never_emits_a_blank_line() {
    let lines = wrap_cell("A very long header that wraps", 11);
    assert_eq!(texts(&lines), ["A very long", "header that", "wraps"]);

    let code = "\x1b[38;5;245m";
    let cell = format!("{code}foo \x1b[39m bar");
    let lines = wrap_cell(&cell, 3);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].close_style);
    assert_eq!(lines[1].text, "bar");
    assert!(!lines[1].style.is_active());

    let leading = format!("{code}  configuration\x1b[39m");
    let lines = wrap_cell(&leading, 7);
    assert_eq!(texts(&lines), ["configu", "ration\x1b[39m"]);
    assert!(lines.iter().all(|line| line.style.is_active()));
    for narrow in 1..17 {
        for line in wrap_cell(&leading, narrow) {
            assert!(has_visible_text(line.text), "width {narrow}");
        }
    }
}

#[test]
fn a_break_advances_past_zero_width_units() {
    assert_eq!(texts(&wrap_cell("foo \u{200B} bar", 3)), ["foo", "bar"]);

    for cell in [
        "foo \u{FE0F} bar",
        "\u{200B} supercalifragilistic",
        "\u{200E} word and more",
        "a\u{200B} \u{200B} b",
        "e\u{301}e\u{301} combining marks",
        "wide \u{4E2D}\u{6587} text",
    ] {
        for width in 2..12 {
            for line in wrap_cell(cell, width) {
                assert!(line.width <= width, "{cell:?} at {width}");
            }
        }
    }
}

#[test]
fn a_style_the_tracker_cannot_restore_is_reset_before_the_padding() {
    let lines = wrap_cell("\x1b[48;5;236mfoo bar\x1b[49m", 3);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].close_style);
    assert!(!lines[1].style.is_active());
}

#[test]
fn a_link_with_spaces_in_its_target_reopens_on_every_line() {
    let open = "\x1b]8;id=1;https://example.com/a b\x1b\\";
    let cell = format!("{open}spaced reference text{OSC8_CLOSE} now");
    let lines = wrap_cell(&cell, 9);
    assert_eq!(
        texts(&lines),
        [
            format!("{open}spaced").as_str(),
            "reference",
            format!("text{OSC8_CLOSE} now").as_str()
        ]
    );
    assert_eq!(lines[0].hyperlink, None);
    assert!(lines[0].close_hyperlink);
    assert_eq!(lines[1].hyperlink, Some(open));
    assert!(lines[1].close_hyperlink);
    assert_eq!(lines[2].hyperlink, Some(open));
    assert!(!lines[2].close_hyperlink);
}
