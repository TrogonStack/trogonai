use std::sync::Arc;

use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_images::{NoSnapshots, SnapshotUnavailableError};
use trogonai_harness_text::Composer;

use super::*;
use crate::paste::PasteId;
use crate::picker::ProviderPickerStage;
use crate::scalar::Owner;
use crate::vertical::PreferredColumn;

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

fn traced() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("input")))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn span(start: usize, end: usize) -> Span {
    Span::new(start, end).expect("a forwards range")
}

fn editor_holding(text: &str) -> Editor {
    let mut editor = Editor::new();
    editor.composer_mut().set_text(text);
    editor
}

fn select(composer: &mut Composer, start: usize, end: usize) {
    composer.begin_selection(start);
    composer.extend_selection(end);
}

fn attachment(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/pictures/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: Some(format!("/snap/image-{id}.bin")),
        snapshot_sha256: Some("c".repeat(64)),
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

/// A ring holding `text`, cut out of a composer that held only that.
fn ring_holding(text: &str) -> KillRing {
    let mut ring = KillRing::new();
    let mut source = editor_holding(text);
    let bounds = LineBounds::of(text, text.len());
    assert_eq!(
        ring.delete_range(&tracer(), &mut source, None, bounds, span(0, text.len()),),
        Ok(true)
    );
    ring
}

fn yanking<'turn>(
    images: Option<&'turn mut ImageBlocks>,
    copier: &'turn dyn SnapshotCopier,
    first_image_id: usize,
) -> Yanking<'turn> {
    Yanking {
        images,
        copier,
        first_image_id,
        max_len: 4096,
    }
}

#[test]
fn a_line_prefix_goes_out_of_the_composer_and_comes_back_where_the_cursor_is() {
    let text = "alpha\nleftMIDright";
    let mut editor = editor_holding(text);
    editor.composer.set_cursor("alpha\nleftMID".len());
    assert!(editor.rejection.begin(Owner::Composer));
    editor
        .pickers
        .begin_provider_picker_flow("vercel", "account", ProviderPickerStage::Team);
    editor
        .pickers
        .provider_highlight_mut(ProviderPickerStage::Team)
        .expect("the team stage has a list")
        .select(4);

    let bounds = LineBounds::of(text, editor.composer.cursor());
    let mut ring = KillRing::new();
    assert_eq!(
        ring.delete_range(
            &tracer(),
            &mut editor,
            None,
            bounds,
            span(bounds.start(), bounds.cursor()),
        ),
        Ok(true)
    );
    assert_eq!(editor.composer.text(), "alpha\nright");
    assert_eq!(ring.text(), "leftMID");
    assert_eq!(editor.composer.cursor(), 6);
    assert_eq!(editor.rejection.owner(), None);
    assert_eq!(
        editor.pickers.provider_highlight(ProviderPickerStage::Team),
        Some(Default::default())
    );

    editor
        .pickers
        .provider_highlight_mut(ProviderPickerStage::Team)
        .expect("the team stage has a list")
        .scroll_to(3);

    assert_eq!(
        ring.yank(&tracer(), &mut editor, yanking(None, &NoSnapshots, 1),),
        Ok(Yank::Inserted(0))
    );
    assert_eq!(editor.composer.text(), "alpha\nleftMIDright");
    assert_eq!(ring.text(), "leftMID");
    assert_eq!(
        editor.pickers.provider_highlight(ProviderPickerStage::Team),
        Some(Default::default())
    );
}

#[test]
fn a_yank_that_would_not_fit_leaves_the_composer_and_the_ring_alone() {
    let ring = ring_holding("XY");

    let mut editor = editor_holding("abc");
    assert!(
        editor
            .vertical
            .apply_target(&mut editor.composer, &editor.entities, Some(2), PreferredColumn::new(2),)
    );
    assert!(editor.rejection.begin(Owner::Composer));

    assert_eq!(
        ring.yank(
            &tracer(),
            &mut editor,
            Yanking {
                images: None,
                copier: &NoSnapshots,
                first_image_id: 1,
                max_len: 4,
            },
        ),
        Ok(Yank::LimitExceeded(2))
    );
    assert_eq!(editor.composer.text(), "abc");
    assert_eq!(ring.text(), "XY");
    assert_eq!(editor.vertical.preferred_column(), Some(PreferredColumn::new(2)));
    assert_eq!(editor.rejection.owner(), Some(Owner::Composer));
}

#[test]
fn a_ring_holding_nothing_has_nothing_to_put_back() {
    let ring = KillRing::new();
    let mut editor = editor_holding("abc");

    assert_eq!(
        ring.yank(&tracer(), &mut editor, yanking(None, &NoSnapshots, 1)),
        Ok(Yank::Inactive)
    );
    assert_eq!(editor.composer.text(), "abc");
}

#[test]
fn a_cursor_is_assigned_to_the_logical_line_it_sits_on() {
    let cases = [
        ("", 0, 0, 0, 0),
        ("alpha", 99, 0, 5, 5),
        ("alpha\nbeta\ngamma", 5, 0, 5, 5),
        ("alpha\nbeta\ngamma", 6, 6, 6, 10),
        ("alpha\n\nbeta", 6, 6, 6, 6),
        ("alpha\n", 6, 6, 6, 6),
        ("\nalpha", 0, 0, 0, 0),
        ("\nalpha", 1, 1, 1, 6),
    ];

    for (text, cursor, start, at, end) in cases {
        let bounds = LineBounds::of(text, cursor);
        assert_eq!(
            (bounds.start(), bounds.cursor(), bounds.end()),
            (start, at, end),
            "text {text:?} cursor {cursor}"
        );
        assert_eq!(bounds.line(), span(start, end));
    }
}

#[test]
fn a_cut_grows_to_whole_placeholders_and_refuses_to_leave_the_line() {
    let pastes = PastedBlocks::from_iter([PastedBlock::new(PasteId::new(7), "outer", span(3, 12))]);
    let images = [ImageToken {
        span: span(12, 20),
        id: ImageId::new(8),
    }];

    assert_eq!(
        actual_delete_range(
            &pastes,
            &images,
            LineBounds {
                line: span(0, 20),
                cursor: 11,
            },
            span(11, 13),
        ),
        Some(span(3, 20))
    );
    assert_eq!(
        actual_delete_range(
            &pastes,
            &[],
            LineBounds {
                line: span(10, 20),
                cursor: 11,
            },
            span(11, 12),
        ),
        None
    );
}

#[test]
fn a_cut_that_would_take_half_a_placeholder_cuts_nothing() {
    let block = PastedBlock::new(PasteId::new(1), "hidden", Span::empty());
    let placeholder = block.placeholder();
    let text = format!("ab\n{placeholder}");
    let block = PastedBlock::new(PasteId::new(1), "hidden", span(3, 3 + placeholder.len()));

    let mut editor = editor_holding(&text);
    editor.entities.register_pasted_block(block);

    let mut ring = KillRing::new();
    assert_eq!(
        ring.delete_range(
            &tracer(),
            &mut editor,
            None,
            LineBounds {
                line: span(4, text.len()),
                cursor: 5,
            },
            span(5, 6),
        ),
        Ok(false)
    );
    assert_eq!(editor.composer.text(), text);
    assert!(ring.is_empty());
}

#[test]
fn cutting_nothing_out_leaves_the_ring_holding_what_it_held() {
    let mut ring = ring_holding("kept");
    let mut editor = editor_holding("abc");

    assert_eq!(
        ring.delete_range(&tracer(), &mut editor, None, LineBounds::of("abc", 1), span(1, 1),),
        Ok(false)
    );
    assert_eq!(ring.text(), "kept");
    assert_eq!(editor.composer.text(), "abc");
}

#[test]
fn cutting_a_paste_out_takes_the_words_it_stood_for() {
    let block = PastedBlock::new(PasteId::new(1), "one\ntwo", Span::empty());
    let placeholder = block.placeholder();
    let text = format!("a{placeholder}b");
    let block = PastedBlock::new(PasteId::new(1), "one\ntwo", span(1, 1 + placeholder.len()));

    let mut editor = editor_holding(&text);
    editor.entities.register_pasted_block(block);

    let (tracer, sink) = traced();
    let mut ring = KillRing::new();
    assert_eq!(
        ring.delete_range(
            &tracer,
            &mut editor,
            None,
            LineBounds::of(&text, text.len()),
            span(1, 2),
        ),
        Ok(true)
    );
    assert_eq!(ring.text(), "one\ntwo");
    assert_eq!(editor.composer.text(), "ab");
    assert_eq!(editor.composer.cursor(), 1);
    assert!(editor.entities.pastes().is_empty());
    assert!(
        sink.written()
            .contains("kind=paste id=1 backing_bytes=7 reason=atomic_line_delete"),
        "{}",
        sink.written()
    );
}

#[test]
fn cutting_an_image_out_hands_the_attachment_over_to_the_ring() {
    let placeholder = image_placeholder(3);
    let text = format!("x{placeholder}y");
    let token = ImageToken {
        span: span(1, 1 + placeholder.len()),
        id: ImageId::new(3),
    };

    let mut editor = editor_holding(&text);
    editor.entities.register_image_token(token);
    let mut held = vec![attachment(3)];

    let (tracer, sink) = traced();
    let mut ring = KillRing::new();
    assert_eq!(
        ring.delete_range(
            &tracer,
            &mut editor,
            Some(&mut held),
            LineBounds::of(&text, 0),
            span(1, 2),
        ),
        Ok(true)
    );
    assert_eq!(ring.text(), placeholder);
    assert_eq!(ring.images(), [attachment(3)]);
    assert_eq!(
        ring.image_tokens(),
        [ImageToken {
            span: span(0, placeholder.len()),
            id: ImageId::new(3),
        }]
    );
    assert_eq!(editor.composer.text(), "xy");
    assert!(editor.entities.images().is_empty());
    assert!(held.is_empty(), "the turn let go of what it was holding");
    assert!(
        sink.written().contains("kind=image id=3 reason=atomic_line_delete"),
        "{}",
        sink.written()
    );
}

#[test]
fn a_yank_renumbers_its_images_and_gives_each_one_its_own_snapshot() {
    let placeholder = image_placeholder(3);
    let text = format!("x{placeholder}y");
    let mut editor = editor_holding(&text);
    editor.entities.register_image_token(ImageToken {
        span: span(1, 1 + placeholder.len()),
        id: ImageId::new(3),
    });
    let mut held = vec![attachment(3)];
    let mut ring = KillRing::new();
    assert_eq!(
        ring.delete_range(
            &tracer(),
            &mut editor,
            Some(&mut held),
            LineBounds::of(&text, 0),
            span(1, 2),
        ),
        Ok(true)
    );

    let mut target = editor_holding("|");
    target.composer.set_cursor(1);
    let mut carried = ImageBlocks::new();
    assert_eq!(
        ring.yank(&tracer(), &mut target, yanking(Some(&mut carried), &Renaming, 5),),
        Ok(Yank::Inserted(1))
    );

    let renumbered = image_placeholder(5);
    assert_eq!(target.composer.text(), format!("|{renumbered}"));
    assert_eq!(
        target.entities.images(),
        [ImageToken {
            span: span(1, 1 + renumbered.len()),
            id: ImageId::new(5),
        }]
    );
    assert_eq!(carried.len(), 1);
    assert_eq!(carried[0].id, 5);
    assert_eq!(carried[0].path, "/pictures/3.png");
    assert_eq!(carried[0].snapshot_path.as_deref(), Some("/snap/image-5.bin"));
    assert_eq!(ring.images(), [attachment(3)], "the ring keeps its own copy");
}

#[test]
fn a_yank_carrying_images_needs_somebody_to_hold_them() {
    let placeholder = image_placeholder(3);
    let text = format!("x{placeholder}y");
    let mut editor = editor_holding(&text);
    editor.entities.register_image_token(ImageToken {
        span: span(1, 1 + placeholder.len()),
        id: ImageId::new(3),
    });
    let mut held = vec![attachment(3)];
    let mut ring = KillRing::new();
    assert_eq!(
        ring.delete_range(
            &tracer(),
            &mut editor,
            Some(&mut held),
            LineBounds::of(&text, 0),
            span(1, 2),
        ),
        Ok(true)
    );

    let mut target = editor_holding("|");
    assert_eq!(
        ring.yank(&tracer(), &mut target, yanking(None, &Renaming, 5)),
        Err(KillError::MissingImageOwner)
    );
    assert_eq!(target.composer.text(), "|");

    let mut carried = ImageBlocks::new();
    assert_eq!(
        ring.yank(&tracer(), &mut target, yanking(Some(&mut carried), &NoSnapshots, 5),),
        Err(KillError::SnapshotUnavailable)
    );
    assert_eq!(target.composer.text(), "|");
    assert!(carried.is_empty());
}

#[test]
fn a_cut_with_an_image_nobody_holds_is_refused_before_anything_moves() {
    let placeholder = image_placeholder(3);
    let text = format!("x{placeholder}y");
    let mut editor = editor_holding(&text);
    editor.entities.register_image_token(ImageToken {
        span: span(1, 1 + placeholder.len()),
        id: ImageId::new(3),
    });

    let mut ring = KillRing::new();
    assert_eq!(
        ring.delete_range(&tracer(), &mut editor, None, LineBounds::of(&text, 0), span(1, 2),),
        Err(KillError::MissingImage)
    );
    assert_eq!(editor.composer.text(), text);
    assert_eq!(editor.entities.images().len(), 1);
    assert!(ring.is_empty());
}

#[test]
fn a_yank_writes_over_the_selection_it_lands_on() {
    let ring = ring_holding("XY");
    let mut editor = editor_holding("abcdef");
    select(&mut editor.composer, 1, 4);

    assert_eq!(
        ring.yank(&tracer(), &mut editor, yanking(None, &NoSnapshots, 1)),
        Ok(Yank::Inserted(0))
    );
    assert_eq!(editor.composer.text(), "aXYef");
    assert!(editor.composer.selection().is_none());
    assert_eq!(editor.composer.cursor(), 3);
}

#[test]
fn a_cut_takes_the_space_a_binding_typed_only_when_the_space_goes_too() {
    let text = "$demo hello";
    let owning = SkillToken::new(span(0, 5), "demo", "/skills/demo.md", None).copied_to(span(0, 5), true);

    for (end, expected) in [(6, true), (5, false)] {
        let mut editor = editor_holding(text);
        editor.entities.register_skill_token(owning.clone());

        let mut ring = KillRing::new();
        assert_eq!(
            ring.delete_range(&tracer(), &mut editor, None, LineBounds::of(text, 0), span(0, end),),
            Ok(true)
        );
        assert_eq!(ring.skill_tokens().len(), 1, "cut up to {end}");
        assert_eq!(ring.skill_tokens()[0].span(), span(0, 5), "cut up to {end}");
        assert_eq!(
            ring.skill_tokens()[0].owns_trailing_separator(),
            expected,
            "cut up to {end}"
        );
    }
}

#[test]
fn a_yank_puts_a_skill_token_back_where_the_text_landed() {
    let text = "$demo hello";
    let mut editor = editor_holding(text);
    editor
        .entities
        .register_skill_token(SkillToken::new(span(0, 5), "demo", "/skills/demo.md", None));

    let mut ring = KillRing::new();
    assert_eq!(
        ring.delete_range(&tracer(), &mut editor, None, LineBounds::of(text, 0), span(0, 5),),
        Ok(true)
    );

    let mut target = editor_holding("say ");
    target.composer.set_cursor(4);
    assert_eq!(
        ring.yank(&tracer(), &mut target, yanking(None, &NoSnapshots, 1)),
        Ok(Yank::Inserted(0))
    );
    assert_eq!(target.composer.text(), "say $demo");
    assert_eq!(target.entities.skills().len(), 1);
    assert_eq!(target.entities.skills()[0].span(), span(4, 9));
    assert_eq!(target.entities.skills()[0].name(), "demo");
}

#[test]
fn a_ring_reset_for_a_new_session_says_what_it_let_go_of() {
    let (tracer, sink) = traced();
    let mut ring = ring_holding("kept");

    ring.reset_for_session(&tracer);
    assert!(ring.is_empty());
    assert!(
        sink.written()
            .contains("kill ring dropped bytes=4 images=0 skills=0 reason=session_reset"),
        "{}",
        sink.written()
    );

    let (tracer, sink) = traced();
    ring.reset_for_session(&tracer);
    assert_eq!(sink.written(), "", "an empty ring has nothing to say");
}
