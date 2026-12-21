use super::*;

fn advanced(stream: &mut ScalarStream, owner: Owner, bytes: &[u8]) -> Step {
    let mut last = Step::default();
    for byte in bytes {
        last = stream.advance(owner, *byte);
    }
    last
}

#[test]
fn a_character_arrives_whole_or_not_at_all() {
    let mut stream = ScalarStream::new();

    let step = stream.advance(Owner::Composer, 0xe2);
    assert_eq!(step, Step::default());
    assert!(stream.has_pending());

    let step = stream.advance(Owner::Composer, 0x82);
    assert_eq!(step, Step::default());

    let step = stream.advance(Owner::Composer, 0xac);
    let scalar = step.scalar().expect("a character");
    assert_eq!(scalar.character(), '€');
    assert_eq!(scalar.owner(), Owner::Composer);
    assert!(step.dropped().is_none());
    assert!(!stream.has_pending());
}

#[test]
fn the_byte_that_cuts_a_character_short_is_still_read_as_the_next_one() {
    let mut stream = ScalarStream::new();
    let step = advanced(&mut stream, Owner::Composer, &[0xe2, 0x28]);

    assert_eq!(step.scalar().map(Scalar::character), Some('('));
    let dropped = step.dropped().expect("a loss");
    assert_eq!(dropped.reason(), DropReason::InvalidUtf8);
    assert_eq!(dropped.bytes(), 1);
    assert!(!stream.has_pending());
}

#[test]
fn a_half_read_character_is_lost_when_the_field_changes_under_it() {
    let mut stream = ScalarStream::new();
    stream.advance(Owner::Composer, 0xe2);
    let step = stream.advance(Owner::QuestionFreeform, 0xc3);

    let dropped = step.dropped().expect("a loss");
    assert_eq!(dropped.reason(), DropReason::OwnerChanged);
    assert_eq!(dropped.owner(), Owner::Composer);
    assert_eq!(dropped.bytes(), 1);
    assert!(step.scalar().is_none());
    assert!(stream.has_pending());
}

#[test]
fn what_is_half_read_is_named_when_it_is_thrown_away() {
    let mut stream = ScalarStream::new();
    stream.advance(Owner::ApprovalAmendment, 0xe2);

    let pending = stream.reset().expect("something half read");
    assert_eq!(pending.owner(), Owner::ApprovalAmendment);
    assert_eq!(pending.bytes(), 1);
    assert!(!stream.has_pending());
    assert_eq!(stream.reset(), None);
}

#[test]
fn a_byte_that_starts_nothing_is_counted_alone() {
    let mut stream = ScalarStream::new();
    let step = stream.advance(Owner::Composer, 0x80);

    let dropped = step.dropped().expect("a loss");
    assert_eq!(dropped.reason(), DropReason::InvalidUtf8);
    assert_eq!(dropped.owner(), Owner::Composer);
    assert_eq!(dropped.bytes(), 1);
    assert!(!stream.has_pending());
}

#[test]
fn a_character_that_only_claims_to_be_one_is_refused_at_the_last_byte() {
    let mut stream = ScalarStream::new();
    let step = advanced(&mut stream, Owner::Composer, &[0xc0, 0xaf]);

    let dropped = step.dropped().expect("a loss");
    assert_eq!(dropped.reason(), DropReason::InvalidUtf8);
    assert_eq!(dropped.bytes(), 2);
    assert!(step.scalar().is_none());
    assert!(!stream.has_pending());
}

#[test]
fn the_field_that_lost_bytes_is_blamed_for_the_byte_that_took_them() {
    let mut stream = ScalarStream::new();
    stream.advance(Owner::Composer, 0xf0);
    stream.advance(Owner::Composer, 0x9f);
    let step = stream.advance(Owner::QuestionFreeform, 0xff);

    let dropped = step.dropped().expect("a loss");
    assert_eq!(dropped.reason(), DropReason::OwnerChanged);
    assert_eq!(dropped.owner(), Owner::Composer);
    assert_eq!(dropped.bytes(), 3);
    assert!(!stream.has_pending());
}
