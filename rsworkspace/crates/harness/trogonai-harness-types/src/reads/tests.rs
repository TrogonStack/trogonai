use super::*;

#[test]
fn a_view_narrower_than_the_file_still_carries_the_whole_files_digest() {
    let narrowed = ReadCoverage::FileHashed;

    assert!(
        narrowed.covers_file(),
        "the digest is what a later overwrite compares against, and it is complete"
    );
    assert!(
        !narrowed.covers_model_view(),
        "the model was shown a range, so it has not seen what an overwrite would delete"
    );
}

#[test]
fn a_read_that_stopped_short_covers_neither_the_file_nor_the_view() {
    assert!(!ReadCoverage::Partial.covers_file());
    assert!(!ReadCoverage::Partial.covers_model_view());
    assert!(ReadCoverage::FileShown.covers_file());
}
