//! Semantic notice hyperlinks survive physical row boundaries.

#![allow(clippy::unwrap_used)]

use trogonai_harness_auth::{PickerStage, PickerView, SignInSnapshot};
use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_render::picker_presentation::compose_auth_picker_row;
use trogonai_harness_render::transcript_blocks::{Styles, render_semantic_notice};
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_types::NoticeTone;

#[test]
fn semantic_notice_links_keep_their_target_and_underline_on_every_physical_row() {
    let target = "https://issuer.test/authorize?state=synthetic";
    for label in ["Open the sign-in page", "AuthorizeWithSyntheticProvider"] {
        for width in [1, 2, 3, 5, 9, 18, 80] {
            let body = format!("Before \x1b]8;;{target}\x1b\\{label}\x1b]8;;\x1b\\ after");
            let output = render_semantic_notice("auth", NoticeTone::Neutral, &body, Styles::default(), width);
            let mut linked = String::new();
            for row in output.split(|b| *b == b'\n') {
                let mut grid = Grid::new(width + 1, 2).unwrap();
                grid.feed(row).unwrap();
                grid.feed(b"!").unwrap();
                for col in 1..=width + 1 {
                    let cell = grid.cell_at(1, col).unwrap();
                    assert_eq!(
                        cell.style.hyperlink_id != 0,
                        cell.style.flags.underline,
                        "width {width}, row {row:?}, cell {cell:?}"
                    );
                    if cell.style.hyperlink_id != 0 {
                        assert_eq!(grid.hyperlink_url(cell.style.hyperlink_id), Some(target.as_bytes()));
                        linked.push(cell.codepoint);
                    }
                    if cell.codepoint == '!' {
                        assert_eq!(cell.style.hyperlink_id, 0, "row must close its link");
                    }
                }
                let mut diff = String::new();
                Grid::new(width + 1, 2).unwrap().diff_to(&grid, &mut diff);
                if (1..=width + 1).any(|col| grid.cell_at(1, col).unwrap().style.hyperlink_id != 0) {
                    assert!(diff.contains(target), "{diff:?}");
                }
            }
            assert_eq!(linked.replace(' ', ""), label.replace(' ', ""));
        }
    }
}

#[test]
fn provider_picker_actions_are_bounded_and_close_terminal_state() {
    let theme = RenderTheme::default();
    for provider in ["Vercel", "Codex", "Grok"] {
        for target in [
            "https://issuer.test/activate?state=synthetic",
            "https://issuer.test/\x1b[2J\x07",
            "https://issuer.test/é",
            "",
            "javascript:alert(1)",
        ] {
            let view = PickerView {
                active: true,
                stage: PickerStage::SignIn,
                sign_in: SignInSnapshot::awaiting_browser(provider, target),
                ..PickerView::default()
            };
            for width in 1..=80 {
                let row = compose_auth_picker_row(&theme, &view, 2, 7, width);
                let eligible = trogonai_harness_text::terminal_link::WebLinkTarget::new(target).is_some();
                let linked = eligible && usize::from(width) >= 10 + format!("Authorize with {provider}").len();
                assert_eq!(row.contains("\x1b]8;"), linked, "{width}: {row:?}");
                let mut grid = Grid::new(width + 1, 2).unwrap();
                grid.feed(row.as_bytes()).unwrap();
                grid.feed(b"!").unwrap();
                for col in 1..=width + 1 {
                    let cell = grid.cell_at(1, col).unwrap();
                    assert_eq!(cell.style.flags.underline, cell.style.hyperlink_id != 0);
                    if cell.style.hyperlink_id != 0 {
                        assert_eq!(grid.hyperlink_url(cell.style.hyperlink_id), Some(target.as_bytes()));
                    }
                    if cell.codepoint == '!' {
                        assert_eq!(cell.style.hyperlink_id, 0);
                    }
                }
            }
        }
    }
}
