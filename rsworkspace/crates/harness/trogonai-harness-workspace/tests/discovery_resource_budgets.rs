#![allow(clippy::unwrap_used)]
//! Resource exhaustion must not produce an apparently complete repository view.

use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_workspace::{
    DiscoveryGap, DiscoveryLimits, DiscoveryOptions, FileDiscovery, RepositoryLimitError, RepositoryLimits, Source,
    WorkspaceRoot,
};

fn index(paths: &[&str]) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend_from_slice(&2_u32.to_be_bytes());
    bytes.extend_from_slice(&u32::try_from(paths.len()).unwrap().to_be_bytes());
    for path in paths {
        let start = bytes.len();
        bytes.extend_from_slice(&[0; 24]);
        bytes.extend_from_slice(&0o100_644_u32.to_be_bytes());
        bytes.extend_from_slice(&[0; 32]);
        bytes.extend_from_slice(&u16::try_from(path.len()).unwrap().to_be_bytes());
        bytes.extend_from_slice(path.as_bytes());
        bytes.push(0);
        while !(bytes.len() - start).is_multiple_of(8) {
            bytes.push(0);
        }
    }
    bytes.extend_from_slice(&[0x37; 20]);
    bytes
}

fn repository() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_directory("/w/.git/objects")
        .with_directory("/w/.git/refs")
        .with_bytes("/w/.git/index", index(&["keep.txt", "also.txt"]))
        .with_file("/w/keep.txt", "keep")
        .with_file("/w/also.txt", "also")
}

fn limits(files: usize, bytes: u64, records: usize, path: usize, names: usize) -> RepositoryLimits {
    RepositoryLimits::new(
        NonZeroUsize::new(files).unwrap(),
        NonZeroU64::new(bytes).unwrap(),
        NonZeroUsize::new(records).unwrap(),
        NonZeroUsize::new(path).unwrap(),
        NonZeroUsize::new(names).unwrap(),
    )
}

fn discover(
    files: MemoryFileSystem,
    limits: RepositoryLimits,
) -> Result<trogonai_harness_workspace::Discovered, trogonai_harness_workspace::DiscoveryError> {
    block_on(
        FileDiscovery::new(Arc::new(files)).files(
            &WorkspaceRoot::new("/w").unwrap(),
            &DiscoveryOptions::new()
                .with_limits(DiscoveryLimits::default().with_repository_limits(limits))
                .sorted(),
            &CancelToken::new(),
        ),
    )
}

fn assert_limit(limits: RepositoryLimits, expected: RepositoryLimitError) {
    let result = discover(repository(), limits);
    assert!(
        matches!(result, Err(trogonai_harness_workspace::DiscoveryError::ResourceLimit(actual)) if actual == expected),
        "exhaustion must refuse the whole repository view: {result:?}"
    );
}

#[test]
fn metadata_attempt_exhaustion_is_a_typed_public_failure() {
    assert_limit(limits(1, 4096, 100, 2048, 4096), RepositoryLimitError::MetadataFiles);
}

#[test]
fn source_byte_exhaustion_is_a_typed_public_failure() {
    assert_limit(limits(100, 1, 100, 2048, 4096), RepositoryLimitError::MetadataBytes);
}

#[test]
fn parsed_record_exhaustion_is_a_typed_public_failure() {
    assert_limit(limits(100, 4096, 1, 2048, 4096), RepositoryLimitError::ParsedRecords);
}

#[test]
fn decoded_path_exhaustion_is_a_typed_public_failure() {
    assert_limit(limits(100, 4096, 100, 1, 4096), RepositoryLimitError::PathBytes);
}

#[test]
fn decoded_name_exhaustion_is_a_typed_public_failure() {
    assert_limit(limits(100, 4096, 100, 2048, 1), RepositoryLimitError::DecodedNameBytes);
}

#[test]
fn sufficient_repository_allowances_preserve_the_complete_view() {
    let found = discover(repository(), limits(100, 4096, 100, 2048, 4096)).unwrap();
    assert_eq!(found.source, Source::Repository);
    assert!(!found.incomplete(), "{found:?}");
    let paths: Vec<_> = found.paths.iter().map(|path| path.as_str()).collect();
    assert_eq!(paths, ["also.txt", "keep.txt"]);
}

#[test]
fn malformed_present_repository_metadata_cannot_claim_complete_coverage() {
    let found = discover(
        repository().with_bytes("/w/.git/index", b"not a Git index".to_vec()),
        limits(100, 4096, 100, 2048, 4096),
    )
    .unwrap();
    assert!(found.incomplete(), "{found:?}");
    assert!(found.coverage.count(DiscoveryGap::RepositoryMetadataUnavailable) > 0);
}

#[test]
fn optional_missing_repository_metadata_preserves_complete_coverage() {
    let files = MemoryFileSystem::new()
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_directory("/w/.git/objects")
        .with_directory("/w/.git/refs")
        .with_file("/w/untracked.txt", "untracked");
    let found = discover(files, limits(100, 4096, 100, 2048, 4096)).unwrap();
    assert_eq!(found.source, Source::Repository);
    assert!(!found.incomplete(), "{found:?}");
    assert!(found.paths.is_empty());
}

#[test]
fn config_comments_do_not_spend_the_decoded_name_allowance() {
    let config = format!("{}[core]\nignorecase = false\n", "# comment\n".repeat(500));
    assert!(config.len() > 256);
    let found = discover(
        repository().with_file("/w/.git/config", config),
        limits(100, 16_384, 100, 2048, 256),
    )
    .unwrap();
    assert_eq!(found.source, Source::Repository);
    assert!(!found.incomplete(), "{found:?}");
    assert_eq!(found.paths.len(), 2);
}
