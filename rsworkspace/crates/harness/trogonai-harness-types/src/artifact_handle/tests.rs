use super::{ArtifactHandle, InvalidArtifactHandleError};
use crate::ContentHash;

#[test]
fn a_content_addressed_handle_authenticates_exact_bytes() {
    let digest = ContentHash::of(b"saved output");
    let handle = ArtifactHandle::new("trogonai-command-123.log", ".log").expect("a .log handle");
    let sealed = handle.content_addressed(&digest);

    assert_eq!(sealed.as_str(), "trogonai-command-123-1b2a9cb5a0298dcb.log");
    assert!(sealed.matches_digest(&digest));
    assert!(!sealed.matches_digest(&ContentHash::of(b"xaved output")));
}

#[test]
fn a_handle_that_was_never_sealed_carries_no_digest() {
    let handle = ArtifactHandle::new("trogonai-command-123.log", ".log").expect("a .log handle");
    assert!(handle.digest_hex().is_none());
    assert!(!handle.matches_digest(&ContentHash::of(b"saved output")));
}

#[test]
fn a_stem_that_only_looks_like_a_digest_is_not_one() {
    let uppercase = ArtifactHandle::new("trogonai-command-1B2A9CB5A0298DCB.log", ".log").expect("a .log handle");
    assert!(uppercase.digest_hex().is_none());

    let too_short = ArtifactHandle::new("trogonai-command-1b2a9cb5.log", ".log").expect("a handle");
    assert!(too_short.digest_hex().is_none());
}

#[test]
fn a_handle_is_only_a_handle_alongside_the_suffix_it_ends_with() {
    assert_eq!(
        ArtifactHandle::new("trogonai-command-123.log", ".bin"),
        Err(InvalidArtifactHandleError)
    );
    assert_eq!(
        ArtifactHandle::new("trogonai-command-123.log", ""),
        Err(InvalidArtifactHandleError)
    );
}

#[test]
fn sealing_keeps_the_suffix_where_it_was() {
    let handle = ArtifactHandle::new("trogonai-command-replay-9-1-0.bin", ".bin").expect("a handle");
    let sealed = handle.content_addressed(&ContentHash::of(b"frames"));
    assert_eq!(sealed.suffix(), ".bin");
    assert!(sealed.stem().starts_with("trogonai-command-replay-9-1-0-"));
}
