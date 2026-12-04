use std::sync::Arc;

use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_images::image_placeholder;

use super::*;

fn traced() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("input")))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn span(start: usize, end: usize) -> Span {
    Span::new(start, end).expect("a forward range")
}

fn paste(id: usize, text: &str, start: usize) -> PastedBlock {
    let block = PastedBlock::new(PasteId::new(id), text, Span::empty());
    let placeholder = block.placeholder();
    PastedBlock::new(PasteId::new(id), text, span(start, start + placeholder.len()))
}

fn image(id: usize, start: usize) -> ImageToken {
    ImageToken {
        span: span(start, start + image_placeholder(id).len()),
        id: ImageId::new(id),
    }
}

fn skill(name: &str, start: usize) -> SkillToken {
    SkillToken::new(
        span(start, start + 1 + name.len()),
        name,
        format!("/skills/{name}.md"),
        None,
    )
}

#[test]
fn a_placeholder_the_text_still_spells_out_is_the_entity_at_its_start() {
    let mut entities = RegisteredEntities::new();
    entities.register_pasted_block(paste(1, "first\nsecond", 0));

    let found = entities
        .entity_starting_at("[Pasted text #1, 2 lines]", 0)
        .expect("the placeholder is written where it says it is");
    assert_eq!(found.kind(), EntityKind::Paste(PasteId::new(1)));
    assert_eq!(found.index(), 0);
    assert_eq!(found.span(), span(0, 25));
}

#[test]
fn a_placeholder_the_text_no_longer_spells_out_is_not_registered_after_all() {
    let mut entities = RegisteredEntities::new();
    entities.register_pasted_block(paste(1, "first\nsecond", 0));

    assert!(
        entities.entity_starting_at("[Pasted text #1, 3 lines]", 0).is_none(),
        "a line count that disagrees is a different placeholder"
    );
}

#[test]
fn a_registration_the_text_dropped_does_not_hide_a_live_one_beside_it() {
    let mut entities = RegisteredEntities::new();
    entities.register_pasted_block(PastedBlock::new(PasteId::new(1), "wiped", Span::empty()));
    entities.register_pasted_block(paste(2, "first\nsecond", 0));

    let found = entities
        .entity_starting_at("[Pasted text #2, 2 lines]", 0)
        .expect("the live block starts here too");
    assert_eq!(found.kind(), EntityKind::Paste(PasteId::new(2)));
}

#[test]
fn an_edit_outside_a_token_moves_it_and_an_edit_inside_destroys_it() {
    let (tracer, _sink) = traced();
    let mut entities = RegisteredEntities::new();
    entities.register_skill_token(skill("review", 4));

    entities.shift_for_insert(&tracer, 2, 3);
    assert_eq!(entities.skills()[0].span(), span(7, 14));

    entities.adjust_for_delete(&tracer, span(8, 9));
    assert!(
        entities.skills().is_empty(),
        "a deletion reaching into the token leaves no token"
    );
}

#[test]
fn binding_a_skill_writes_the_token_the_cursor_and_the_separator_together() {
    let (tracer, _sink) = traced();
    let mut entities = RegisteredEntities::new();
    let mut composer = Composer::new();
    composer.set_text("$rev");

    entities
        .bind_skill_token(&tracer, &mut composer, span(0, 4), "review", "/skills/review.md", None)
        .expect("the range is the text that is there");

    assert_eq!(composer.text(), "$review ");
    assert_eq!(composer.cursor(), 8);
    let token = &entities.skills()[0];
    assert_eq!(token.span(), span(0, 7));
    assert_eq!(token.name(), "review");
    assert_eq!(token.path(), Path::new("/skills/review.md"));
    assert!(token.owns_trailing_separator());
    assert!(token.is_placed_in(composer.text()));
}

#[test]
fn a_second_space_typed_where_the_binding_already_typed_one_is_swallowed() {
    let (tracer, _sink) = traced();
    let mut entities = RegisteredEntities::new();
    let mut composer = Composer::new();
    composer.set_text("$rev");
    entities
        .bind_skill_token(&tracer, &mut composer, span(0, 4), "review", "/skills/review.md", None)
        .expect("the range is the text that is there");

    assert!(entities.claim_pending_auto_separator(composer.text(), composer.cursor(), ' '));
    assert!(!entities.skills()[0].owns_trailing_separator());
    assert_eq!(composer.text(), "$review ");
    assert!(
        !entities.claim_pending_auto_separator(composer.text(), composer.cursor(), ' '),
        "the debt is settled once"
    );
}

#[test]
fn a_keystroke_that_is_not_the_space_owed_drops_the_debt_rather_than_settling_it() {
    let (tracer, _sink) = traced();
    let mut entities = RegisteredEntities::new();
    let mut composer = Composer::new();
    composer.set_text("$rev");
    entities
        .bind_skill_token(&tracer, &mut composer, span(0, 4), "review", "/skills/review.md", None)
        .expect("the range is the text that is there");

    assert!(!entities.claim_pending_auto_separator(composer.text(), composer.cursor(), 'x'));
    assert!(
        entities.skills()[0].owns_trailing_separator(),
        "the space is still the binding's until somebody claims it"
    );
    assert!(!entities.claim_pending_auto_separator(composer.text(), composer.cursor(), ' '));
}

#[test]
fn a_file_completion_owes_the_same_space_a_binding_would() {
    let mut entities = RegisteredEntities::new();
    entities.mark_file_completion_separator("src/main.rs ", 12, 11);
    assert!(entities.claim_pending_auto_separator("src/main.rs ", 12, ' '));

    entities.mark_file_completion_separator("src/main.rs ", 5, 11);
    assert!(
        !entities.claim_pending_auto_separator("src/main.rs ", 5, ' '),
        "a cursor that moved away is not the one the completion left"
    );
}

#[test]
fn giving_up_on_the_space_leaves_the_next_one_to_be_typed_for_real() {
    let mut entities = RegisteredEntities::new();
    entities.mark_file_completion_separator("src/main.rs ", 12, 11);
    entities.discard_pending_auto_separator();
    assert!(!entities.claim_pending_auto_separator("src/main.rs ", 12, ' '));
}

#[test]
fn deleting_a_skill_token_forward_takes_the_space_it_typed_with_it() {
    let (tracer, _sink) = traced();
    let mut entities = RegisteredEntities::new();
    let mut composer = Composer::new();
    composer.set_text("$rev");
    entities
        .bind_skill_token(&tracer, &mut composer, span(0, 4), "review", "/skills/review.md", None)
        .expect("the range is the text that is there");

    let found = entities
        .entity_starting_at(composer.text(), 0)
        .expect("the token is written where it says");
    assert_eq!(entities.atomic_forward_delete_end(composer.text(), 0, found), 8);
    assert_eq!(
        entities.atomic_forward_delete_end(composer.text(), 3, found),
        7,
        "a delete from inside the token takes only the token"
    );
}

#[test]
fn a_space_the_person_typed_themselves_is_not_taken_by_a_forward_delete() {
    let mut entities = RegisteredEntities::new();
    entities.register_skill_token(skill("review", 0));

    let found = entities
        .entity_starting_at("$review ", 0)
        .expect("the token is written where it says");
    assert_eq!(
        entities.atomic_forward_delete_end("$review ", 0, found),
        7,
        "the token never claimed that space"
    );
}

#[test]
fn an_image_placeholder_is_found_by_the_id_it_names() {
    let mut entities = RegisteredEntities::new();
    entities.register_image_token(image(3, 5));

    let text = format!("look {}", image_placeholder(3));
    let found = entities
        .entity_starting_at(&text, 5)
        .expect("the placeholder is written where it says");
    assert_eq!(found.kind(), EntityKind::Image(ImageId::new(3)));
    assert!(
        entities.entity_starting_at("look [Image #4]", 5).is_none(),
        "a placeholder naming another image is not this one"
    );
}

#[test]
fn removing_an_image_says_which_attachment_nothing_stands_for_any_more() {
    let (tracer, sink) = traced();
    let mut entities = RegisteredEntities::new();
    entities.register_image_token(image(3, 0));
    entities.register_pasted_block(paste(1, "first\nsecond", 14));

    let text = format!("{}    [Pasted text #1, 2 lines]", image_placeholder(3));
    let image_entity = entities
        .entity_starting_at(&text, 0)
        .expect("the placeholder is written where it says");
    assert_eq!(entities.remove(&tracer, image_entity), Some(ImageId::new(3)));

    let paste_entity = entities
        .entity_starting_at(&text, 14)
        .expect("the placeholder is written where it says");
    assert_eq!(
        entities.remove(&tracer, paste_entity),
        None,
        "a paste has nothing outside the field holding it"
    );
    assert!(entities.images().is_empty());
    assert!(entities.pastes().is_empty());

    let written = sink.written();
    assert!(
        written.contains("kind=image id=3 reason=atomic_entity_delete"),
        "{written}"
    );
    assert!(
        written.contains("kind=paste id=1 backing_bytes=12 reason=atomic_entity_delete"),
        "{written}"
    );
}

#[test]
fn an_entity_is_found_by_where_it_ends_and_by_what_it_holds() {
    let mut entities = RegisteredEntities::new();
    entities.register_skill_token(skill("review", 4));
    let text = "say $review now";

    assert!(entities.entity_ending_at(text, 11).is_some());
    assert!(entities.entity_ending_at(text, 10).is_none());
    assert!(entities.entity_containing(text, 7).is_some());
    assert!(
        entities.entity_containing(text, 4).is_none(),
        "an offset at the edge is beside the token, not in it"
    );
    assert!(entities.entity_ending_at_or_containing(text, 11).is_some());
    assert!(entities.entity_ending_at_or_containing(text, 7).is_some());
    assert!(entities.entity_starting_at_or_containing(text, 4).is_some());
    assert!(entities.entity_starting_at_or_containing(text, 7).is_some());
    assert!(entities.entity_starting_at_or_containing(text, 12).is_none());
}

#[test]
fn an_edit_is_told_which_entity_it_would_break_before_the_text_changes() {
    let mut entities = RegisteredEntities::new();
    entities.register_skill_token(skill("review", 4));

    let found = entities
        .entity_overlapping(span(6, 20))
        .expect("the edit reaches into the token");
    assert_eq!(found.kind(), EntityKind::Skill);
    assert!(
        entities.entity_overlapping(span(11, 20)).is_none(),
        "an edit beginning where the token ends touches none of it"
    );
}

#[test]
fn a_session_reset_forgets_everything_and_starts_numbering_again() {
    let (tracer, sink) = traced();
    let mut entities = RegisteredEntities::new();
    entities.register_pasted_block(paste(1, "first\nsecond", 0));
    entities.register_image_token(image(3, 40));
    entities.register_skill_token(skill("review", 60));
    entities.set_next_paste_id(PasteId::new(8));

    entities.reset_for_session(&tracer);

    assert!(entities.pastes().is_empty());
    assert!(entities.images().is_empty());
    assert!(entities.skills().is_empty());
    assert_eq!(entities.next_paste_id(), PasteId::new(1));
    assert!(
        sink.written()
            .contains("pasted blocks dropped count=1 reason=session_reset"),
        "{}",
        sink.written()
    );
}

#[test]
fn clearing_the_tokens_keeps_the_pastes_the_field_would_still_send() {
    let mut entities = RegisteredEntities::new();
    entities.register_pasted_block(paste(1, "first\nsecond", 0));
    entities.register_image_token(image(3, 40));
    entities.register_skill_token(skill("review", 60));

    entities.clear_image_and_skill_tokens();

    assert_eq!(entities.pastes().len(), 1);
    assert!(entities.images().is_empty());
    assert!(entities.skills().is_empty());
}

#[test]
fn a_paste_id_never_repeats_one_a_restored_history_already_used() {
    let entities = RegisteredEntities::new();
    let restored = [paste(4, "a", 0), paste(2, "b", 40)];

    assert_eq!(entities.next_paste_id_after(&restored), Some(PasteId::new(5)));
    assert_eq!(
        entities.next_paste_id_after(&[]),
        Some(PasteId::new(1)),
        "a history with nothing in it leaves the count where it was"
    );
    assert_eq!(entities.next_paste_id_after(&[paste(usize::MAX, "a", 0)]), None);
}

#[test]
fn a_token_bound_before_a_word_types_its_own_space_and_before_punctuation_does_not() {
    assert!(skill_token_inserted_len("", 0, "review") == 8);
    assert_eq!(
        skill_token_inserted_len("$rev now", 4, "review"),
        7,
        "the space that is already there is not typed twice"
    );
    assert_eq!(
        skill_token_inserted_len("$revnow", 4, "review"),
        8,
        "a word running straight on wants separating"
    );
    assert_eq!(
        skill_token_inserted_len("$rev, then", 4, "review"),
        7,
        "punctuation belongs to the token it follows"
    );
}

#[test]
fn replacing_the_registrations_leaves_no_debt_from_the_ones_before() {
    let (tracer, _sink) = traced();
    let mut entities = RegisteredEntities::new();
    let mut composer = Composer::new();
    composer.set_text("$rev");
    entities
        .bind_skill_token(&tracer, &mut composer, span(0, 4), "review", "/skills/review.md", None)
        .expect("the range is the text that is there");

    entities.replace(
        [paste(1, "first\nsecond", 0)].into_iter().collect(),
        vec![image(3, 40)],
        vec![skill("deploy", 60)],
    );

    assert_eq!(entities.pastes().len(), 1);
    assert_eq!(entities.images().len(), 1);
    assert_eq!(entities.skills()[0].name(), "deploy");
    assert!(!entities.claim_pending_auto_separator(composer.text(), composer.cursor(), ' '));
}

#[test]
fn a_range_reaching_past_the_composer_binds_nothing() {
    let (tracer, _sink) = traced();
    let mut entities = RegisteredEntities::new();
    let mut composer = Composer::new();
    composer.set_text("$rev");

    assert_eq!(
        entities.bind_skill_token(&tracer, &mut composer, span(0, 9), "review", "/skills/review.md", None,),
        Err(ReplacedRangeNotInTextError)
    );
    assert_eq!(composer.text(), "$rev");
    assert!(entities.skills().is_empty());
}

#[test]
fn a_skill_token_typed_into_stops_being_one_thing_to_step_over() {
    let mut entities = RegisteredEntities::new();
    entities.register_skill_token(skill("review", 4));

    entities.convert_skill_token_containing(4);
    assert_eq!(
        entities.skills().len(),
        1,
        "an offset at the edge is not inside the token"
    );
    entities.convert_skill_token_containing(7);
    assert!(entities.skills().is_empty());
}

#[test]
fn a_paste_an_insertion_landed_inside_is_dropped_and_the_trace_says_which() {
    let (tracer, sink) = traced();
    let mut entities = RegisteredEntities::new();
    entities.register_pasted_block(paste(1, "first\nsecond", 0));
    entities.register_image_token(image(3, 40));

    entities.shift_for_insert(&tracer, 10, 2);

    assert!(entities.pastes().is_empty());
    assert_eq!(
        entities.images()[0].span,
        span(42, 42 + image_placeholder(3).len()),
        "an image after the insertion moves along with the text"
    );
    let written = sink.written();
    assert!(
        written.contains("kind=paste id=1 backing_bytes=12 reason=interior_insert"),
        "{written}"
    );
}

#[test]
fn an_image_a_deletion_reached_into_is_dropped_and_the_trace_says_which() {
    let (tracer, sink) = traced();
    let mut entities = RegisteredEntities::new();
    entities.register_image_token(image(3, 5));

    entities.adjust_for_delete(&tracer, span(6, 8));

    assert!(entities.images().is_empty());
    assert!(
        sink.written().contains("kind=image id=3 reason=range_delete"),
        "{}",
        sink.written()
    );
}

#[test]
fn an_insertion_of_nothing_moves_nothing_and_says_nothing() {
    let (tracer, sink) = traced();
    let mut entities = RegisteredEntities::new();
    entities.register_skill_token(skill("review", 4));

    entities.shift_for_insert(&tracer, 0, 0);

    assert_eq!(entities.skills()[0].span(), span(4, 11));
    assert!(sink.written().is_empty());
}

#[test]
fn a_space_typed_at_the_end_of_a_token_is_no_longer_the_token_s_to_claim() {
    let (tracer, _sink) = traced();
    let mut entities = RegisteredEntities::new();
    let mut composer = Composer::new();
    composer.set_text("$rev");
    entities
        .bind_skill_token(&tracer, &mut composer, span(0, 4), "review", "/skills/review.md", None)
        .expect("the range is the text that is there");

    entities.shift_for_insert(&tracer, 7, 1);
    assert!(
        !entities.skills()[0].owns_trailing_separator(),
        "something else was typed where the space was, so the space is not the token's"
    );
}

#[test]
fn entities_are_held_in_the_order_their_placeholders_appear() {
    let mut entities = RegisteredEntities::new();
    entities.register_image_token(image(2, 30));
    entities.register_image_token(image(1, 0));
    entities.register_skill_token(skill("deploy", 20));
    entities.register_skill_token(skill("review", 4));

    assert_eq!(
        entities.images().iter().map(|token| token.id).collect::<Vec<_>>(),
        vec![ImageId::new(1), ImageId::new(2)]
    );
    assert_eq!(
        entities.skills().iter().map(SkillToken::name).collect::<Vec<_>>(),
        vec!["review", "deploy"]
    );
}
