use trogonai_harness_host::trace::ScopeFilter;
use trogonai_harness_images::{NoSnapshots, SnapshotUnavailableError};

use super::*;
use crate::paste::PasteId;
use crate::rejection::RejectionNotice;
use crate::scalar::Owner;
use crate::vertical::{PreferredColumn, VerticalNavigation};

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

fn span(start: usize, end: usize) -> Span {
    Span::new(start, end).expect("a forwards range")
}

fn attachment(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/tmp/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: Some(format!("/snap/image-{id}.bin")),
        snapshot_sha256: Some("f".repeat(64)),
    }
}

/// A copier that renames rather than copies, so a test needs no disk.
struct Renaming;

impl SnapshotCopier for Renaming {
    fn copy(&self, source: &ImageAttachment, new_id: usize) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Ok(ImageAttachment {
            id: new_id,
            snapshot_path: Some(format!("/snap/image-{new_id}.bin")),
            ..source.clone()
        })
    }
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
fn a_step_off_either_end_of_history_lands_nowhere() {
    assert_eq!(navigation_target(None, 0, Direction::Older), Target::Unchanged);
    assert_eq!(navigation_target(None, 3, Direction::Older), Target::Entry(2));
    assert_eq!(navigation_target(Some(0), 3, Direction::Older), Target::Unchanged);
    assert_eq!(navigation_target(Some(0), 3, Direction::Newer), Target::Entry(1));
    assert_eq!(navigation_target(Some(2), 3, Direction::Newer), Target::Draft);
    assert_eq!(navigation_target(None, 3, Direction::Newer), Target::Unchanged);
    assert_eq!(navigation_target(Some(3), 3, Direction::Older), Target::Unchanged);
}

#[test]
fn sending_the_same_thing_twice_records_it_once_and_the_oldest_falls_off() {
    let mut history = PromptHistory::new();
    history.record(2, "one", &[], &[], &[], &[]);
    history.record(2, "one", &[], &[], &[], &[]);
    history.record(2, "two", &[], &[], &[], &[]);
    history.record(2, "three", &[], &[], &[], &[]);

    assert_eq!(history.len(), 2);
    assert_eq!(history.entry_text(0), Some("two"));
    assert_eq!(history.entry_text(1), Some("three"));
    assert_eq!(history.entry_text(2), None);
}

#[test]
fn walking_into_history_and_back_out_gives_the_unsent_draft_back() {
    let mut history = PromptHistory::new();
    history.install_text_entries(&["older", "newer"]);

    let mut editor = Editor::new();
    editor.composer.set_text("unsent draft");
    aim_at_column(&mut editor, 4, 4);
    assert!(editor.rejection.begin(Owner::Composer));

    assert_eq!(
        history
            .navigate(
                &tracer(),
                Direction::Older,
                &mut editor,
                Recalling {
                    images: None,
                    copier: &NoSnapshots,
                    first_image_id: 1,
                    max_len: 4096,
                }
            )
            .expect("a text-only recall"),
        Recall::Moved(0)
    );
    assert_eq!(editor.composer.text(), "newer");
    assert_eq!(history.draft_text(), Some("unsent draft"));
    assert_eq!(history.active_index(), Some(1));
    assert_eq!(editor.vertical, VerticalNavigation::new());
    assert_eq!(editor.rejection, RejectionNotice::new());

    assert_eq!(
        history
            .navigate(
                &tracer(),
                Direction::Newer,
                &mut editor,
                Recalling {
                    images: None,
                    copier: &NoSnapshots,
                    first_image_id: 1,
                    max_len: 4096,
                }
            )
            .expect("a text-only recall"),
        Recall::Moved(0)
    );
    assert_eq!(editor.composer.text(), "unsent draft");
    assert_eq!(history.draft_text(), None);
    assert_eq!(history.active_index(), None);
}

#[test]
fn an_entry_that_would_not_fit_leaves_the_composer_and_the_walk_alone() {
    let mut history = PromptHistory::new();
    history.install_text_entries(&["oversized"]);

    let mut editor = Editor::new();
    editor.composer.set_text("draft");
    aim_at_column(&mut editor, 2, 2);

    assert_eq!(
        history
            .navigate(
                &tracer(),
                Direction::Older,
                &mut editor,
                Recalling {
                    images: None,
                    copier: &NoSnapshots,
                    first_image_id: 1,
                    max_len: 4,
                }
            )
            .expect("a refusal is not a failure"),
        Recall::LimitExceeded("oversized".len())
    );
    assert_eq!(editor.composer.text(), "draft");
    assert_eq!(history.active_index(), None);
    assert_eq!(history.draft_text(), None);
    assert_eq!(editor.vertical.preferred_column(), Some(PreferredColumn::new(2)));
}

#[test]
fn a_recalled_prompt_gets_fresh_image_ids_and_its_own_snapshots() {
    let text = "see [Image #7] and [Image #9] here";
    let first = text.find("[Image #7]").expect("a placeholder");
    let second = text.find("[Image #9]").expect("a placeholder");
    let recorded = Entry::new(
        text,
        &[],
        &[attachment(7), attachment(9)],
        &[
            ImageToken {
                span: span(first, first + "[Image #7]".len()),
                id: ImageId::new(7),
            },
            ImageToken {
                span: span(second, second + "[Image #9]".len()),
                id: ImageId::new(9),
            },
        ],
        &[],
    );

    let prepared = recorded
        .prepare_recall(1, &Renaming)
        .expect("the entry describes itself");
    assert_eq!(prepared.text(), "see [Image #1] and [Image #2] here");
    assert_eq!(
        prepared.images().iter().map(|image| image.id).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(prepared.images()[1].snapshot_path.as_deref(), Some("/snap/image-2.bin"));
    assert_eq!(prepared.images()[0].path, "/tmp/7.png");
    assert_eq!(prepared.image_tokens()[1].span.start(), second);
}

#[test]
fn renumbering_moves_everything_that_pointed_past_a_placeholder() {
    let text = "[Image #10] tail $skill";
    let recorded = Entry::new(
        text,
        &[],
        &[attachment(10)],
        &[ImageToken {
            span: span(0, "[Image #10]".len()),
            id: ImageId::new(10),
        }],
        &[SkillToken::new(
            span(text.find("$skill").expect("a token"), text.len()),
            "skill",
            "/skills/skill.md",
            None,
        )],
    );

    let prepared = recorded
        .prepare_recall(1, &Renaming)
        .expect("the entry describes itself");
    assert_eq!(prepared.text(), "[Image #1] tail $skill");
    let moved = prepared.skill_tokens()[0].span();
    assert_eq!(&prepared.text()[moved.start()..moved.end()], "$skill");
}

#[test]
fn an_entry_whose_text_lost_its_placeholder_is_not_recalled() {
    let recorded = Entry::new(
        "no placeholder here",
        &[],
        &[attachment(1)],
        &[ImageToken {
            span: span(0, 10),
            id: ImageId::new(1),
        }],
        &[],
    );
    assert_eq!(recorded.prepare_recall(1, &Renaming), Err(RecallError::InvalidEntry));
}

#[test]
fn an_entry_carrying_more_images_than_placeholders_is_not_recalled() {
    let recorded = Entry::new("", &[], &[attachment(1)], &[], &[]);
    assert_eq!(recorded.prepare_recall(1, &Renaming), Err(RecallError::InvalidEntry));
}

#[test]
fn a_snapshot_that_cannot_be_copied_abandons_the_recall() {
    let text = "[Image #4]";
    let recorded = Entry::new(
        text,
        &[],
        &[attachment(4)],
        &[ImageToken {
            span: span(0, text.len()),
            id: ImageId::new(4),
        }],
        &[],
    );
    assert_eq!(
        recorded.prepare_recall(1, &NoSnapshots),
        Err(RecallError::SnapshotUnavailable)
    );
}

#[test]
fn a_recall_carrying_images_needs_somebody_to_hold_them() {
    let text = "[Image #4]";
    let mut history = PromptHistory::new();
    history.record(
        8,
        text,
        &[],
        &[attachment(4)],
        &[ImageToken {
            span: span(0, text.len()),
            id: ImageId::new(4),
        }],
        &[],
    );

    let mut editor = Editor::new();
    assert_eq!(
        history.navigate(
            &tracer(),
            Direction::Older,
            &mut editor,
            Recalling {
                images: None,
                copier: &Renaming,
                first_image_id: 1,
                max_len: 4096,
            }
        ),
        Err(RecallError::MissingImageOwner)
    );
    assert_eq!(editor.composer.text(), "");

    let mut images: ImageBlocks = Vec::new();
    assert_eq!(
        history
            .navigate(
                &tracer(),
                Direction::Older,
                &mut editor,
                Recalling {
                    images: Some(&mut images),
                    copier: &Renaming,
                    first_image_id: 1,
                    max_len: 4096,
                }
            )
            .expect("an owner was lent"),
        Recall::Moved(1)
    );
    assert_eq!(editor.composer.text(), "[Image #1]");
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].id, 1);
    assert_eq!(editor.entities.images()[0].id, ImageId::new(1));
}

#[test]
fn a_recall_hands_out_paste_ids_none_of_the_recalled_ones_repeat() {
    let text = "[Paste #3]";
    let mut history = PromptHistory::new();
    history.record(
        8,
        text,
        &[PastedBlock::new(PasteId::new(3), "a pasted block", span(0, text.len()))],
        &[],
        &[],
        &[],
    );

    let mut editor = Editor::new();
    assert_eq!(
        history
            .navigate(
                &tracer(),
                Direction::Older,
                &mut editor,
                Recalling {
                    images: None,
                    copier: &NoSnapshots,
                    first_image_id: 1,
                    max_len: 4096,
                }
            )
            .expect("a paste-only recall"),
        Recall::Moved(0)
    );
    assert_eq!(editor.entities.next_paste_id(), PasteId::new(4));
    assert_eq!(editor.entities.pastes().len(), 1);
}

#[test]
fn matching_pending_images_can_be_claimed_from_the_latest_entry() {
    let text = "[Image #1]";
    let images = vec![attachment(1)];
    let tokens = vec![ImageToken {
        span: span(0, text.len()),
        id: ImageId::new(1),
    }];
    let mut history = PromptHistory::new();
    history.record(8, text, &[], &images, &tokens, &[]);

    assert!(history.claim_latest_image_snapshots(&images));
    assert!(!history.claim_latest_image_snapshots(&[]));
    assert!(!history.claim_latest_image_snapshots(&[attachment(2)]));
}

#[test]
fn a_navigation_snapshot_moves_the_pending_draft_and_position() {
    let mut history = PromptHistory::new();
    history.install_text_entries(&["older", "newer"]);

    let mut editor = Editor::new();
    editor.composer.set_text("unsent draft");
    aim_at_column(&mut editor, 4, 4);
    assert!(editor.rejection.begin(Owner::Composer));

    assert_eq!(
        history
            .navigate(
                &tracer(),
                Direction::Older,
                &mut editor,
                Recalling {
                    images: None,
                    copier: &NoSnapshots,
                    first_image_id: 1,
                    max_len: 4096,
                }
            )
            .expect("a text-only recall"),
        Recall::Moved(0)
    );
    assert_eq!(history.active_index(), Some(1));

    let nav = history.take_navigation();
    assert_eq!(history.draft_text(), None);
    assert_eq!(history.active_index(), None);

    history.restore_navigation(nav);
    assert_eq!(history.draft_text(), Some("unsent draft"));
    assert_eq!(history.active_index(), Some(1));
}

#[test]
fn clearing_history_forgets_the_walk_through_it_as_well() {
    let mut history = PromptHistory::new();
    history.install_text_entries(&["one", "two"]);

    let mut editor = Editor::new();
    editor.composer.set_text("draft");
    assert_eq!(
        history
            .navigate(
                &tracer(),
                Direction::Older,
                &mut editor,
                Recalling {
                    images: None,
                    copier: &NoSnapshots,
                    first_image_id: 1,
                    max_len: 4096,
                }
            )
            .expect("a text-only recall"),
        Recall::Moved(0)
    );
    assert_eq!(history.active_index(), Some(1));
    assert_eq!(history.draft_text(), Some("draft"));

    history.clear();
    assert!(history.is_empty());
    assert_eq!(history.entry(0), None);
    assert_eq!(history.active_index(), None);
    assert_eq!(history.draft_text(), None);
    assert_eq!(editor.composer.text(), "two");
}
