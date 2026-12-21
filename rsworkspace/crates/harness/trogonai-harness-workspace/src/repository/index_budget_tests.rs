use super::build::{TestEntry, build_index};
use super::*;

use std::num::{NonZeroU64, NonZeroUsize};

fn budget(records: usize, path_bytes: usize, decoded_bytes: usize) -> RepositoryBudget {
    let limits = crate::RepositoryLimits::new(
        NonZeroUsize::new(100).unwrap(),
        NonZeroU64::new(1024 * 1024).unwrap(),
        NonZeroUsize::new(records).unwrap(),
        NonZeroUsize::new(path_bytes).unwrap(),
        NonZeroUsize::new(decoded_bytes).unwrap(),
    );
    crate::discovery_budget::DiscoveryBudget::new(
        crate::discovery_budget::DiscoveryLimits::default().with_repository_limits(limits),
    )
    .repository
}

#[test]
fn decoded_paths_at_the_limit_survive_every_supported_index_encoding() {
    for version in [2, 3, 4] {
        for hash in [HashFormat::Sha1, HashFormat::Sha256] {
            let bytes = build_index(version, hash, &[TestEntry::file("abcde")], b"");
            let parsed = parse_index(&bytes, hash, &mut budget(1, 5, 15), &CancelToken::new()).unwrap();
            assert_eq!(parsed[0].path, "abcde");
        }
    }
}

#[test]
fn overlong_paths_are_refused_before_materialized_names_are_charged() {
    for version in [2, 3, 4] {
        let bytes = build_index(version, HashFormat::Sha1, &[TestEntry::file("abcde")], b"");
        let mut allowance = budget(1, 4, 100);
        assert_eq!(
            parse_index(&bytes, HashFormat::Sha1, &mut allowance, &CancelToken::new()),
            Err(IndexUnavailable::ResourceLimit(RepositoryLimitError::PathBytes)),
        );
        assert_eq!(allowance.names(100), Ok(()));
    }
}

#[test]
fn compressed_paths_are_bounded_by_the_decoded_name_and_not_the_encoded_suffix() {
    let bytes = build_index(
        4,
        HashFormat::Sha1,
        &[TestEntry::file("abcde"), TestEntry::file("abcdef")],
        b"",
    );
    let mut allowance = budget(2, 5, 100);
    assert_eq!(
        parse_index(&bytes, HashFormat::Sha1, &mut allowance, &CancelToken::new()),
        Err(IndexUnavailable::ResourceLimit(RepositoryLimitError::PathBytes)),
    );
    assert_eq!(allowance.names(85), Ok(()));
}

#[test]
fn repeated_compressed_names_spend_the_materialization_allowance_before_copying() {
    let bytes = build_index(
        4,
        HashFormat::Sha1,
        &[TestEntry::file("abcde"), TestEntry::file("abcdf")],
        b"",
    );
    assert_eq!(
        parse_index(&bytes, HashFormat::Sha1, &mut budget(2, 5, 29), &CancelToken::new()),
        Err(IndexUnavailable::ResourceLimit(RepositoryLimitError::DecodedNameBytes)),
    );
    let parsed = parse_index(&bytes, HashFormat::Sha1, &mut budget(2, 5, 30), &CancelToken::new()).unwrap();
    assert_eq!(
        parsed.iter().map(|entry| entry.path.as_str()).collect::<Vec<_>>(),
        ["abcde", "abcdf"]
    );
}

#[test]
fn declared_records_are_charged_before_any_path_is_materialized() {
    let bytes = build_index(2, HashFormat::Sha1, &[TestEntry::file("a"), TestEntry::file("b")], b"");
    let mut allowance = budget(1, 5, 100);
    assert_eq!(
        parse_index(&bytes, HashFormat::Sha1, &mut allowance, &CancelToken::new()),
        Err(IndexUnavailable::ResourceLimit(RepositoryLimitError::ParsedRecords)),
    );
    assert_eq!(allowance.names(100), Ok(()));
}

#[test]
fn repository_record_allowance_persists_across_separate_index_parses() {
    let bytes = build_index(2, HashFormat::Sha1, &[TestEntry::file("a")], b"");
    let mut allowance = budget(1, 5, 100);
    assert!(parse_index(&bytes, HashFormat::Sha1, &mut allowance, &CancelToken::new()).is_ok());
    assert_eq!(
        parse_index(&bytes, HashFormat::Sha1, &mut allowance, &CancelToken::new()),
        Err(IndexUnavailable::ResourceLimit(RepositoryLimitError::ParsedRecords)),
    );
}

#[test]
fn optional_extensions_spend_records_and_never_expose_a_partial_entry_view() {
    let bytes = build_index(2, HashFormat::Sha1, &[TestEntry::file("a")], b"TREE\0\0\0\x02ab");
    assert_eq!(
        parse_index(&bytes, HashFormat::Sha1, &mut budget(1, 5, 100), &CancelToken::new()),
        Err(IndexUnavailable::ResourceLimit(RepositoryLimitError::ParsedRecords)),
    );
    assert!(parse_index(&bytes, HashFormat::Sha1, &mut budget(2, 5, 100), &CancelToken::new()).is_ok());
}

#[test]
fn cancellation_precedes_index_parsing_and_does_not_spend_decode_allowances() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut allowance = budget(1, 5, 100);
    assert_eq!(
        parse_index(b"", HashFormat::Sha1, &mut allowance, &cancel),
        Err(IndexUnavailable::Cancelled)
    );
    assert_eq!(allowance.records(1), Ok(()));
    assert_eq!(allowance.names(100), Ok(()));
}
