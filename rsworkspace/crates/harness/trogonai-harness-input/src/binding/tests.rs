use trogonai_harness_host::trace::ScopeFilter;

use super::*;
use crate::history::{CursorSpan, Edit};
use crate::picker::{InlinePickerKind, ProviderPickerStage};
use crate::scalar::Owner;
use crate::vertical::PreferredColumn;

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

fn span(start: usize, end: usize) -> Span {
    Span::new(start, end).expect("the test wrote the ends in order")
}

#[test]
fn binding_a_skill_settles_everything_the_completion_was_part_of() {
    let mut editor = Editor::new();
    editor.composer_mut().set_text("revnext");
    editor.begin_selection(0);
    editor.extend_selection("rev".len());

    editor
        .history_mut()
        .record(Edit::new(0, "", "a", CursorSpan::new(0, 1)));
    editor
        .history_mut()
        .record(Edit::new(1, "", "b", CursorSpan::new(1, 2)));
    assert!(editor.history_mut().undo().is_some());
    assert!(editor.history().next_undo().is_some());
    assert!(editor.history().next_redo().is_some());

    editor.pickers_mut().slash_highlight_mut().select(4);
    editor.pickers_mut().slash_highlight_mut().scroll_to(2);
    editor.pickers_mut().dismiss_inline_picker(InlinePickerKind::File);
    editor.pickers_mut().model_highlight_mut().select(5);
    editor.pickers_mut().model_highlight_mut().scroll_to(3);
    editor
        .pickers_mut()
        .begin_provider_picker_flow("vercel", "account", ProviderPickerStage::Team);
    editor
        .pickers_mut()
        .provider_highlight_mut(ProviderPickerStage::Team)
        .expect("the team stage has a list")
        .scroll_to(3);
    editor.pickers_mut().file_highlight_mut().select(6);
    editor.pickers_mut().file_highlight_mut().scroll_to(4);
    assert!(editor.vertical.apply_target_with_selection(
        &mut editor.composer,
        &editor.entities,
        Some(3),
        PreferredColumn::new(7),
        true,
    ));
    assert!(editor.rejection_mut().begin(Owner::Composer));

    editor
        .bind_skill_token(
            &tracer(),
            span(0, "rev".len()),
            "review",
            "/tmp/review/SKILL.md",
            Some(SkillSource::WorkspaceCodex),
        )
        .expect("the replaced range is text that is there");

    assert_eq!(editor.composer().text(), "$review next");
    assert_eq!(editor.composer().cursor(), "$review ".len());
    assert_eq!(editor.composer().selection(), None);

    let token = editor.entities().skills().first().expect("the token was registered");
    assert_eq!(token.span(), span(0, "$review".len()));
    assert_eq!(token.name(), "review");
    assert_eq!(token.path(), std::path::Path::new("/tmp/review/SKILL.md"));
    assert_eq!(token.display_source(), Some(SkillSource::WorkspaceCodex));
    assert!(token.owns_trailing_separator());
    assert!(editor.entities().pending_auto_separator().is_some());

    assert!(editor.history().next_undo().is_none());
    assert!(editor.history().next_redo().is_none());
    assert_eq!(editor.vertical().preferred_column(), None);
    assert_eq!(editor.pickers().slash_highlight(), Default::default());
    assert!(!editor.pickers().is_inline_picker_dismissed(InlinePickerKind::File));
    assert_eq!(editor.pickers().model_highlight(), Default::default());
    assert_eq!(
        editor.pickers().provider_highlight(ProviderPickerStage::Team),
        Some(Default::default())
    );
    assert_eq!(editor.pickers().file_highlight().row(), 6);
    assert_eq!(editor.pickers().file_highlight().window_start(), 4);
    assert_eq!(editor.rejection().owner(), None);
}

#[test]
fn a_range_reaching_past_the_composer_binds_nothing() {
    let mut editor = Editor::new();
    editor.composer_mut().set_text("rev");
    editor
        .history_mut()
        .record(Edit::new(0, "", "a", CursorSpan::new(0, 1)));

    assert_eq!(
        editor.bind_skill_token(&tracer(), span(0, 9), "review", "/tmp/r.md", None),
        Err(ReplacedRangeNotInTextError)
    );
    assert_eq!(editor.composer().text(), "rev");
    assert!(editor.entities().skills().is_empty());
    assert!(editor.history().next_undo().is_some());
}
