//! A link in inline code keeps one identity across the rows it wraps onto.

#![allow(clippy::expect_used)]

use trogonai_harness_render::assistant_wrap::wrap_transcript_assistant_text_interruptible;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_text::markdown_ansi::Theme;
use trogonai_harness_text::markdown_inline::{Inline, LinkIds};

#[path = "inline_code_link_wrap/constants.rs"]
mod constants;
use constants::{COLUMNS, URL};

fn rendered_reply() -> String {
    let mut ids = LinkIds::new();
    let mut out = String::new();
    Inline::new(Theme::trogonai_dark(), &mut ids)
        .write(&format!("Open `{URL}.`"), &mut out)
        .expect("no sink to refuse");
    out
}

#[test]
fn a_wrapped_inline_code_url_reopens_the_same_link_on_every_row() {
    let wrapped =
        wrap_transcript_assistant_text_interruptible::<fn() -> bool>(rendered_reply().as_bytes(), COLUMNS, None)
            .expect("wrap");
    let rows = wrapped.split(|byte| *byte == b'\n').count();
    assert!(rows >= 3, "the URL spans several rows: {wrapped:?}");

    let screen_rows = u16::try_from(rows).expect("a few rows");
    let previous = Grid::new(COLUMNS, screen_rows).expect("a grid");
    let mut next = previous.frame_copy();
    let terminal_bytes: Vec<u8> = wrapped
        .iter()
        .flat_map(|byte| match byte {
            b'\n' => vec![b'\r', b'\n'],
            other => vec![*other],
        })
        .collect();
    next.feed(&terminal_bytes).expect("bytes within the bounds");

    let mut diff = String::new();
    previous.diff_to(&next, &mut diff);

    let open = format!("\x1b]8;id=trogonai-0;{URL}\x1b\\");
    let url_rows = rows - 1;
    assert_eq!(diff.matches(&open).count(), url_rows, "{diff:?}");
    assert!(!diff.contains(&format!("\x1b]8;;{URL}")), "{diff:?}");
    assert_eq!(next.hyperlink_count(), 1);

    let last_row = screen_rows;
    let full_stop = (1..=COLUMNS)
        .rev()
        .find_map(|col| next.cell_at(last_row, col).filter(|cell| cell.codepoint == '.'))
        .expect("the sentence keeps its full stop");
    assert_eq!(full_stop.style.hyperlink_id, 0, "the full stop sits outside the link");
}
