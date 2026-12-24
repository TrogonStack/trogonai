use trogonai_harness_host::trace::ScopeFilter;
use trogonai_harness_images::NoSnapshots;

use super::*;

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

fn span(start: usize, end: usize) -> Span {
    Span::new(start, end).expect("a span whose ends are in order")
}

fn yanking<'turn>(ring_first_image_id: usize) -> Yanking<'turn> {
    Yanking {
        images: None,
        copier: &NoSnapshots,
        first_image_id: ring_first_image_id,
        max_len: 4096,
    }
}

#[test]
fn a_selection_is_what_every_cut_key_takes_and_a_line_is_what_they_stay_inside() {
    let mut editor = Editor::new();
    editor.composer.set_text("alpha\nleftMIDright\ngamma");
    editor.composer.set_cursor("alpha\nleftMID".len());

    let line = span("alpha\n".len(), "alpha\nleftMIDright".len());
    assert_eq!(
        cut_request(&editor, CutKind::LineStart),
        Some(Request {
            bounds: LineBounds::new(line, "alpha\nleftMID".len()),
            range: span("alpha\n".len(), "alpha\nleftMID".len()),
        })
    );
    assert_eq!(
        cut_request(&editor, CutKind::LineEnd),
        Some(Request {
            bounds: LineBounds::new(line, "alpha\nleftMID".len()),
            range: span("alpha\nleftMID".len(), "alpha\nleftMIDright".len()),
        })
    );

    assert!(editor.composer.begin_selection(14));
    assert!(editor.composer.extend_selection(8));
    for kind in [CutKind::WhitespaceWordLeft, CutKind::LineStart, CutKind::LineEnd] {
        assert_eq!(
            cut_request(&editor, kind),
            Some(Request {
                bounds: LineBounds::new(span(8, 14), 14),
                range: span(8, 14),
            }),
            "{kind:?}"
        );
    }
}

#[test]
fn a_cut_at_the_end_of_a_line_takes_the_newline_and_joins_the_line_below() {
    let mut editor = Editor::new();
    editor.composer.set_text("alpha\nbeta");
    editor.composer.set_cursor("alpha".len());

    let mut ring = KillRing::new();
    assert!(
        editor
            .cut(&tracer(), &mut ring, None, CutKind::LineEnd)
            .expect("a cut of plain text")
    );
    assert_eq!(editor.composer.text(), "alphabeta");
    assert_eq!(ring.text(), "\n");
}

#[test]
fn a_cut_key_with_nothing_to_reach_leaves_the_ring_holding_what_it_held() {
    let mut editor = Editor::new();
    editor.composer.set_text("alpha");
    editor.composer.set_cursor(0);

    let mut ring = KillRing::new();
    assert!(
        !editor
            .cut(&tracer(), &mut ring, None, CutKind::LineStart)
            .expect("a cut that names nothing")
    );
    assert!(ring.is_empty());
    assert!(editor.history.next_undo().is_none());
}

#[test]
fn a_plain_cut_and_a_plain_yank_each_leave_one_step_to_walk_back() {
    let mut editor = Editor::new();
    editor.composer.set_text("foo-bar  ");
    editor.composer.set_cursor(editor.composer.len());

    let mut ring = KillRing::new();
    assert!(
        editor
            .cut(&tracer(), &mut ring, None, CutKind::WhitespaceWordLeft)
            .expect("a cut of plain text")
    );
    assert_eq!(editor.composer.text(), "");
    assert_eq!(ring.text(), "foo-bar  ");
    assert_eq!(editor.history.next_undo().map(Edit::removed), Some("foo-bar  "));

    editor.history.clear();
    assert_eq!(
        editor.yank(&tracer(), &ring, yanking(1)).expect("a yank of plain text"),
        Yank::Inserted(0)
    );
    assert_eq!(editor.composer.text(), "foo-bar  ");
    assert_eq!(editor.history.next_undo().map(Edit::inserted), Some("foo-bar  "));
}

#[test]
fn a_cut_and_a_yank_that_carry_a_skill_token_are_where_walking_back_stops() {
    let mut editor = Editor::new();
    editor.composer.set_text("$rev");
    editor
        .bind_skill_token(&tracer(), span(0, "$rev".len()), "review", "/skills/review.md", None)
        .expect("the replaced range is text that is there");

    let mut ring = KillRing::new();
    editor.history.record(Edit::new(0, "", "x", CursorSpan::new(0, 1)));
    assert!(
        editor
            .cut(&tracer(), &mut ring, None, CutKind::LineStart)
            .expect("a cut of a bound skill")
    );
    assert!(editor.history.next_undo().is_none());

    editor.history.record(Edit::new(0, "", "x", CursorSpan::new(0, 1)));
    assert_eq!(
        editor
            .yank(&tracer(), &ring, yanking(1))
            .expect("a yank of a bound skill"),
        Yank::Inserted(0)
    );
    assert!(editor.history.next_undo().is_none());
}
