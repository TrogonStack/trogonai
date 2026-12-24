use super::*;

fn revision(raw: &str) -> Revision {
    Revision::parse(raw).expect("a revision")
}

#[test]
fn text_that_is_not_a_commit_hash_is_not_a_revision() {
    for raw in ["../escape", "0123456g", "", "not-hex", "01234 6"] {
        assert_eq!(Revision::parse(raw), Err(InvalidRevisionError), "accepted {raw:?}");
    }
}

#[test]
fn a_revision_too_short_to_tell_two_builds_apart_is_refused() {
    assert_eq!(Revision::parse("012345"), Err(InvalidRevisionError));
    assert!(Revision::parse("0123456").is_ok());
}

#[test]
fn a_revision_longer_than_a_commit_hash_is_refused() {
    assert!(Revision::parse(&"a".repeat(MAX_REVISION_BYTES)).is_ok());
    assert_eq!(
        Revision::parse(&"a".repeat(MAX_REVISION_BYTES + 1)),
        Err(InvalidRevisionError)
    );
}

#[test]
fn a_build_stamped_with_the_front_of_a_hash_recognizes_the_whole_of_it() {
    let full = revision("0123456789abcdef0123456789abcdef01234567");
    assert!(full.matches_build("0123456789ab"));
    assert!(full.matches_build("0123456789ABCDEF"));
    assert!(!full.matches_build("abcdef012345"));
}

#[test]
fn a_build_stamped_with_almost_nothing_is_never_called_the_same_build() {
    let full = revision("0123456789abcdef0123456789abcdef01234567");
    assert!(!full.matches_build("012345"));
    assert!(!full.matches_build(""));
}

#[test]
fn a_build_that_was_never_stamped_is_never_up_to_date() {
    let full = revision("0123456789abcdef0123456789abcdef01234567");
    assert!(!full.matches_build(UNSTAMPED));
}

#[test]
fn the_form_a_person_reads_is_the_front_of_the_hash() {
    assert_eq!(
        revision("0123456789abcdef0123456789abcdef01234567").short(),
        "0123456789ab"
    );
    assert_eq!(revision("0123456").short(), "0123456");
}
