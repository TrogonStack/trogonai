use super::*;

fn theme() -> RenderTheme {
    RenderTheme::default()
}

fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn panel() -> InfoPanel {
    InfoPanel::new(
        "Status",
        vec![
            InfoPanelRow::text("Session", "abc-123 (saved)"),
            InfoPanelRow::text("Directory", "one two three four five six seven eight"),
            InfoPanelRow::bullets("Grants", vec!["read -> src".to_owned()]),
        ],
    )
}

#[test]
fn values_wrap_under_a_label_column_and_bullets_hang() {
    let lines: Vec<_> = compose_panel_lines(&theme(), &panel(), 36)
        .iter()
        .map(|line| plain(line))
        .collect();
    assert_eq!(lines[0], "Status");
    assert_eq!(lines[1], "Session    abc-123 (saved)");
    assert!(lines.iter().all(|line| visible_width(line) <= 36), "{lines:?}");
    assert!(lines[2].starts_with("Directory  one two"));
    assert!(lines[3].starts_with("           "), "{lines:?}");
    assert_eq!(lines.last().unwrap(), "Grants     - read -> src");
}

#[test]
fn control_bytes_in_values_never_reach_the_terminal() {
    let hostile = InfoPanel::new("T", vec![InfoPanelRow::text("Dir", "a\u{1b}[31mred\u{7}")]);
    let lines = compose_panel_lines(&theme(), &hostile, 40);
    assert!(!lines[1].contains("\u{1b}[31m"));
    assert!(!lines[1].contains('\u{7}'));
}

#[test]
fn an_overflowing_panel_scrolls_with_a_down_hint_and_never_past_its_end() {
    let lines: Vec<String> = (0..10).map(|n| format!("line {n}")).collect();
    let rows = InfoPanelRows {
        lines: &lines,
        scroll: 0,
    };
    let shown = |rows: &InfoPanelRows<'_>| -> Vec<String> {
        (0..4)
            .map(|row| plain(&compose_panel_row(&theme(), rows, row, 4, 40)))
            .collect()
    };
    assert_eq!(shown(&rows), ["line 0", "line 1", "line 2", "\u{25bc} 7 more below"]);
    let end = InfoPanelRows {
        lines: &lines,
        scroll: 99,
    };
    assert_eq!(shown(&end), ["line 7", "line 8", "line 9", "\u{25b2} 7 more above"]);
    assert_eq!(Window::max_scroll(10, 4), 7);
}

#[test]
fn a_panel_that_fits_has_no_hint() {
    let lines = vec!["a".to_owned(), "b".to_owned()];
    let rows = InfoPanelRows {
        lines: &lines,
        scroll: 5,
    };
    assert_eq!(rows.window(4).start, 0);
    assert!(!rows.window(4).hint_row);
}

#[test]
fn one_row_shows_content_without_a_hint() {
    let lines = vec!["a".to_owned(), "b".to_owned()];
    let rows = InfoPanelRows {
        lines: &lines,
        scroll: 0,
    };
    assert_eq!(compose_panel_row(&theme(), &rows, 0, 1, 20), "a");
}
