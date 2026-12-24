#![allow(clippy::unwrap_used)]
//! Actual repository discovery preserves typed index limits and compressed-name accounting.

use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_workspace::{
    DiscoveryBudget, DiscoveryError, DiscoveryLimits, DiscoveryOptions, FileDiscovery, RepositoryLimitError,
    RepositoryLimits, Source, WorkspaceRoot,
};

fn v4_index(paths: &[&str]) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend_from_slice(&4_u32.to_be_bytes());
    bytes.extend_from_slice(&u32::try_from(paths.len()).unwrap().to_be_bytes());
    let mut previous = "";
    for path in paths {
        bytes.extend_from_slice(&[0; 24]);
        bytes.extend_from_slice(&0o100_644_u32.to_be_bytes());
        bytes.extend_from_slice(&[0; 32]);
        bytes.extend_from_slice(&u16::try_from(path.len()).unwrap().to_be_bytes());
        let common = previous.bytes().zip(path.bytes()).take_while(|(a, b)| a == b).count();
        let strip = previous.len() - common;
        assert!(strip < 128, "fixture uses a single-byte Git varint");
        bytes.push(u8::try_from(strip).unwrap());
        bytes.extend_from_slice(&path.as_bytes()[common..]);
        bytes.push(0);
        previous = path;
    }
    bytes.extend_from_slice(&[0xab; 20]);
    bytes
}

fn discovery(paths: &[&str]) -> FileDiscovery {
    let files = MemoryFileSystem::new()
        .with_file("/w/.git/HEAD", "1111111111111111111111111111111111111111\n")
        .with_directory("/w/.git/objects")
        .with_directory("/w/.git/refs")
        .with_bytes("/w/.git/index", v4_index(paths));
    let files = paths
        .iter()
        .fold(files, |files, path| files.with_file(format!("/w/{path}"), "tracked"));
    FileDiscovery::new(Arc::new(files))
}

fn budget(records: usize, path_bytes: usize, names: usize) -> DiscoveryBudget {
    DiscoveryBudget::new(DiscoveryLimits::default().with_repository_limits(RepositoryLimits::new(
        NonZeroUsize::new(100).unwrap(),
        NonZeroU64::new(1024 * 1024).unwrap(),
        NonZeroUsize::new(records).unwrap(),
        NonZeroUsize::new(path_bytes).unwrap(),
        NonZeroUsize::new(names).unwrap(),
    )))
}

fn files(
    discovery: &FileDiscovery,
    budget: &mut DiscoveryBudget,
) -> Result<trogonai_harness_workspace::Discovered, DiscoveryError> {
    block_on(discovery.files_with_budget(
        &WorkspaceRoot::new("/w").unwrap(),
        &DiscoveryOptions::new().sorted(),
        &CancelToken::new(),
        budget,
    ))
}

#[test]
fn compressed_index_suffixes_cannot_bypass_the_decoded_path_limit() {
    let discovery = discovery(&["prefix-a", "prefix-aa"]);
    let result = files(&discovery, &mut budget(10, 8, 1000));
    assert!(
        matches!(
            result,
            Err(DiscoveryError::ResourceLimit(RepositoryLimitError::PathBytes))
        ),
        "{result:?}"
    );
    let result = files(&discovery, &mut budget(10, 9, 1000)).unwrap();
    assert_eq!(result.source, Source::Repository);
    assert!(!result.incomplete());
    assert_eq!(
        result.paths.iter().map(|path| path.as_str()).collect::<Vec<_>>(),
        ["prefix-a", "prefix-aa"]
    );
}

#[test]
fn compressed_index_names_spend_decoded_copy_bytes_instead_of_suffix_bytes() {
    let discovery = discovery(&["prefix-a", "prefix-b"]);
    let result = files(&discovery, &mut budget(10, 8, 30));
    assert!(
        matches!(
            result,
            Err(DiscoveryError::ResourceLimit(RepositoryLimitError::DecodedNameBytes))
        ),
        "{result:?}"
    );
    let result = files(&discovery, &mut budget(10, 8, 48)).unwrap();
    assert!(!result.incomplete());
    assert_eq!(result.paths.len(), 2);
}

#[test]
fn repository_record_allowances_persist_across_public_discovery_calls() {
    let discovery = discovery(&["prefix-a"]);
    let mut allowance = budget(1, 8, 1000);
    let first = files(&discovery, &mut allowance).unwrap();
    assert!(!first.incomplete());
    assert_eq!(first.paths.len(), 1);
    let second = files(&discovery, &mut allowance);
    assert!(
        matches!(
            second,
            Err(DiscoveryError::ResourceLimit(RepositoryLimitError::ParsedRecords))
        ),
        "{second:?}"
    );
}

#[test]
fn tracked_ancestor_names_spend_the_same_decoded_storage_allowance() {
    let discovery = discovery(&["a/b/file"]);
    let result = files(&discovery, &mut budget(10, 8, 27));
    assert!(
        matches!(
            result,
            Err(DiscoveryError::ResourceLimit(RepositoryLimitError::DecodedNameBytes))
        ),
        "{result:?}"
    );
    // Missing ignore files still require owned "a/" and "a/b/" rule bases.
    let result = files(&discovery, &mut budget(10, 8, 34)).unwrap();
    assert!(!result.incomplete());
    assert_eq!(
        result.paths.iter().map(|path| path.as_str()).collect::<Vec<_>>(),
        ["a/b/file"]
    );
}
