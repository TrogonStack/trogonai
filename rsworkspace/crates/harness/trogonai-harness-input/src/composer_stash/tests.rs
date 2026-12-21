use trogonai_harness_host::trace::{ScopeFilter, Tracer};
use trogonai_harness_images::NoSnapshots;
use trogonai_harness_types::{ImageToken, Span};

use super::*;
use crate::entities::SkillToken;
use crate::history::{CursorSpan, Edit};
use crate::paste::{PasteId, PastedBlock};
use crate::prompt_history::{Direction, Recall, Recalling};
use crate::vertical::PreferredColumn;

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

fn view<'a>(editor: &'a mut Editor, prompts: &'a mut PromptHistory) -> ComposerView<'a> {
    ComposerView { editor, prompts }
}

fn aim_at_column(editor: &mut Editor, at: usize, cells: usize) {
    assert!(editor.vertical.apply_target(
        &mut editor.composer,
        &editor.entities,
        Some(at),
        PreferredColumn::new(cells),
    ));
}

#[test]
fn a_round_trip_preserves_draft_text_cursor_and_selection() {
    let mut editor = Editor::new();
    let mut prompts = PromptHistory::new();
    editor.composer.set_text("draft with cursor");
    aim_at_column(&mut editor, 5, 3);
    assert!(editor.composer.begin_selection(2));
    assert!(editor.composer.extend_selection(5));

    let stash = ComposerStash::capture(view(&mut editor, &mut prompts));

    assert_eq!(editor.composer.text(), "");
    assert_eq!(editor.composer.cursor(), 0);
    assert!(editor.composer.selection().is_none());
    assert!(editor.vertical.preferred_column().is_none());

    editor.composer.set_text("query");
    editor.composer.set_cursor(5);

    stash.restore(view(&mut editor, &mut prompts));

    assert_eq!(editor.composer.text(), "draft with cursor");
    assert_eq!(editor.composer.cursor(), 5);
    assert_eq!(
        editor.composer.selection().map(trogonai_harness_text::Selection::start),
        Some(2)
    );
    assert_eq!(
        editor.composer.selection().map(trogonai_harness_text::Selection::end),
        Some(5)
    );
    assert_eq!(editor.vertical.preferred_column(), Some(PreferredColumn::new(3)));
}

#[test]
fn a_round_trip_preserves_registered_entities() {
    let mut editor = Editor::new();
    let mut prompts = PromptHistory::new();
    editor.composer.set_text("draft text");
    editor
        .entities
        .register_pasted_block(PastedBlock::new(PasteId::new(1), "block", Span::new(0, 5).unwrap()));
    editor.entities.register_image_token(ImageToken {
        span: Span::new(0, 5).unwrap(),
        id: trogonai_harness_types::ImageId::new(7),
    });
    editor
        .entities
        .register_skill_token(SkillToken::new(Span::new(6, 11).unwrap(), "skill", "/tmp/s.md", None));
    editor.entities.set_next_paste_id(PasteId::new(9));

    let stash = ComposerStash::capture(view(&mut editor, &mut prompts));

    assert!(editor.entities.pastes().is_empty());
    assert!(editor.entities.images().is_empty());
    assert!(editor.entities.skills().is_empty());
    assert_eq!(editor.entities.next_paste_id(), PasteId::new(1));

    editor
        .entities
        .register_pasted_block(PastedBlock::new(PasteId::new(99), "flow", Span::new(0, 4).unwrap()));

    stash.restore(view(&mut editor, &mut prompts));

    assert_eq!(editor.entities.pastes().len(), 1);
    assert_eq!(editor.entities.pastes().blocks()[0].text(), "block");
    assert_eq!(editor.entities.pastes().blocks()[0].id(), PasteId::new(1));
    assert_eq!(editor.entities.images().len(), 1);
    assert_eq!(editor.entities.images()[0].id, trogonai_harness_types::ImageId::new(7));
    assert_eq!(editor.entities.skills().len(), 1);
    assert_eq!(editor.entities.skills()[0].name(), "skill");
    assert_eq!(editor.entities.next_paste_id(), PasteId::new(9));
}

#[test]
fn a_round_trip_preserves_undo_history_and_drops_flow_edits() {
    let mut editor = Editor::new();
    let mut prompts = PromptHistory::new();
    editor.composer.set_text("ab");
    editor.composer.set_cursor(2);
    editor.history.record(Edit::new(0, "", "ab", CursorSpan::new(0, 2)));
    assert_eq!(editor.history.undo_depth(), 1);

    let stash = ComposerStash::capture(view(&mut editor, &mut prompts));
    assert_eq!(editor.history.undo_depth(), 0);

    editor.composer.set_text("x");
    editor.history.record(Edit::new(0, "", "x", CursorSpan::new(0, 1)));
    assert_eq!(editor.history.undo_depth(), 1);

    stash.restore(view(&mut editor, &mut prompts));

    assert_eq!(editor.composer.text(), "ab");
    assert_eq!(editor.history.undo_depth(), 1);
}

#[test]
fn a_round_trip_preserves_history_navigation_and_drops_the_flows_walk() {
    let mut editor = Editor::new();
    let mut prompts = PromptHistory::new();
    prompts.install_text_entries(&["older", "newer"]);
    editor.composer.set_text("unsent draft");

    assert_eq!(
        prompts
            .navigate(
                &tracer(),
                Direction::Older,
                &mut editor,
                Recalling {
                    images: None,
                    copier: &NoSnapshots,
                    first_image_id: 1,
                    max_len: 4096,
                },
            )
            .expect("text-only history"),
        Recall::Moved(0)
    );
    assert_eq!(editor.composer.text(), "newer");
    assert_eq!(prompts.draft_text(), Some("unsent draft"));
    assert_eq!(prompts.active_index(), Some(1));

    let stash = ComposerStash::capture(view(&mut editor, &mut prompts));
    editor.composer.set_text("flow query");
    assert_eq!(
        prompts
            .navigate(
                &tracer(),
                Direction::Older,
                &mut editor,
                Recalling {
                    images: None,
                    copier: &NoSnapshots,
                    first_image_id: 1,
                    max_len: 4096,
                },
            )
            .expect("text-only history"),
        Recall::Moved(0)
    );
    assert_eq!(prompts.draft_text(), Some("flow query"));

    stash.restore(view(&mut editor, &mut prompts));

    assert_eq!(editor.composer.text(), "newer");
    assert_eq!(prompts.draft_text(), Some("unsent draft"));
    assert_eq!(prompts.active_index(), Some(1));
}
