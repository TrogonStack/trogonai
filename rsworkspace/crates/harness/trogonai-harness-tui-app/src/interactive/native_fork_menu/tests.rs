//! Tests for the native fork menu.

use trogonai_harness_session::fork::ForkTurn;

use super::*;

fn menu(prompts: u64) -> ForkMenu {
    let mut menu = ForkMenu::default();
    menu.open(
        SessionId::new("source").expect("session id"),
        (1..=prompts)
            .map(|position| {
                ForkPoint::new(
                    ForkTurn::new(position).expect("a prompt position"),
                    format!("prompt {position}"),
                )
            })
            .collect(),
    );
    menu
}

fn plain(rows: &[String]) -> Vec<String> {
    rows.iter()
        .map(|row| {
            let mut out = String::new();
            let mut escape = false;
            for character in row.chars() {
                match (escape, character) {
                    (_, '\u{1b}') => escape = true,
                    (true, 'm') => escape = false,
                    (false, _) => out.push(character),
                    _ => {}
                }
            }
            out.trim_end().to_owned()
        })
        .collect()
}

#[test]
fn the_window_opens_on_the_newest_prompt_and_scrolls_to_keep_the_selection_visible() {
    let theme = RenderTheme::default();
    let mut menu = menu(6);

    assert_eq!(
        plain(&menu.rows(&theme, 60, 4)),
        vec![HEADER, "  4. prompt 4", "  5. prompt 5", "> 6. prompt 6"]
    );

    menu.step(MenuStep::Previous);
    assert_eq!(
        plain(&menu.rows(&theme, 60, 4)),
        vec![HEADER, "  3. prompt 3", "  4. prompt 4", "> 5. prompt 5"]
    );

    for _ in 0..4 {
        menu.step(MenuStep::Previous);
    }
    assert_eq!(
        plain(&menu.rows(&theme, 60, 4)),
        vec![HEADER, "> 1. prompt 1", "  2. prompt 2", "  3. prompt 3"]
    );
}

#[test]
fn a_long_prompt_is_cut_to_the_width_of_the_row() {
    let theme = RenderTheme::default();
    let mut menu = ForkMenu::default();
    menu.open(
        SessionId::new("source").expect("session id"),
        vec![ForkPoint::new(
            ForkTurn::new(1).expect("a prompt position"),
            "word ".repeat(40),
        )],
    );
    let rows = plain(&menu.rows(&theme, 20, 4));
    assert_eq!(rows.len(), 2);
    assert!(rows[1].chars().count() <= 20, "{:?}", rows[1]);
    assert!(rows[1].starts_with("> 1. word"));
}

#[test]
fn a_closed_menu_has_no_rows() {
    let mut menu = menu(3);
    menu.close();
    assert!(menu.rows(&RenderTheme::default(), 60, 4).is_empty());
}
