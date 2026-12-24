//! Where the file tools stop, and that stopping exactly at a bound is still a
//! complete answer.
//!
//! Each case builds its own tree: a `MemoryFileSystem` clone shares its
//! contents, so adding a file to one copy would add it to every case.

use serde_json::json;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_tooling::{DispatchOutcome, OutputLimit};
use trogonai_harness_types::{ContentHash, ReadCoverage};

use super::support::{Fixture, repository};

/// Immediate children one directory acquisition retains.
const DIRECTORY_LIMIT: usize = 4096;
/// Raw children a listing reads.
const LISTING_LIMIT: usize = 200;
/// Bytes a read holds of one file.
const SNAPSHOT_LIMIT: usize = 10 * 1024 * 1024;

const DISCOVERY_INCOMPLETE: &str = "discovery may be incomplete";
const RESULTS_INCOMPLETE: &str = "results may be incomplete";
const SCAN_NOTICE: &str = "Directory scan limited; additional entries may be omitted.";
const SNAPSHOT_NOTICE: &str = "file snapshot was capped before EOF.";

/// A repository whose root holds `entries` children: its `.git` and
/// `entries - 1` text files.
fn repository_with_entries(entries: usize) -> MemoryFileSystem {
    (0..entries - 1).fold(repository(MemoryFileSystem::new(), &[]), |files, i| {
        files.with_file(format!("/w/entry-{i:05}.txt"), "alpha\n")
    })
}

fn glob_count(files: MemoryFileSystem) -> DispatchOutcome {
    Fixture::new(files).run("glob_files", json!({"pattern":"*.txt","mode":"count"}))
}

fn grep_absent(files: MemoryFileSystem) -> DispatchOutcome {
    Fixture::new(files).run("grep_files", json!({"pattern":"ABSENT","mode":"count"}))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_directory_of_exactly_the_per_directory_bound_is_walked_completely() {
    let glob = glob_count(repository_with_entries(DIRECTORY_LIMIT));
    assert!(glob.is_success(), "{}", glob.content);
    assert_eq!(
        glob.content,
        format!("[glob] count {} matches for *.txt\n", DIRECTORY_LIMIT - 1)
    );
    let grep = grep_absent(repository_with_entries(DIRECTORY_LIMIT));
    assert!(grep.is_success(), "{}", grep.content);
    assert!(!grep.content.contains(RESULTS_INCOMPLETE), "{}", grep.content);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_directory_past_the_per_directory_bound_is_walked_as_limited() {
    let glob = glob_count(repository_with_entries(DIRECTORY_LIMIT + 1));
    assert!(glob.is_success(), "{}", glob.content);
    assert!(
        glob.content.starts_with(&format!("... {DISCOVERY_INCOMPLETE}")),
        "{}",
        glob.content
    );
    assert!(glob.content.contains("(acquired subset)"), "{}", glob.content);
    let grep = grep_absent(repository_with_entries(DIRECTORY_LIMIT + 1));
    assert!(grep.content.contains(RESULTS_INCOMPLETE), "{}", grep.content);
}

// 128 directories of 256 empty directories each: no directory is wide, but
// walking them all costs more than the 65,536 units one search may spend.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn many_empty_directories_exhaust_the_aggregate_walk_bound() {
    let mut files = repository(MemoryFileSystem::new(), &[]);
    for parent in 0..128 {
        for child in 0..256 {
            files = files.with_directory(format!("/w/group-{parent:03}/empty-{child:03}"));
        }
    }
    let glob = Fixture::new(files.clone()).run("glob_files", json!({"pattern":"**/*.absent"}));
    assert!(glob.is_success(), "{}", glob.content);
    assert!(glob.content.contains(DISCOVERY_INCOMPLETE), "{}", glob.content);
    let grep = Fixture::new(files).run("grep_files", json!({"pattern":"ABSENT"}));
    assert!(grep.is_success(), "{}", grep.content);
    assert!(grep.content.contains(RESULTS_INCOMPLETE), "{}", grep.content);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_tracked_file_under_an_ignore_rule_is_still_found_and_counted_exactly() {
    let files = || {
        repository(
            MemoryFileSystem::new()
                .with_file("/w/.gitignore", "*.tmp\n")
                .with_file("/w/keep.tmp", "literal[0-9]+")
                .with_file("/w/drop.tmp", "literal[0-9]+"),
            &["keep.tmp"],
        )
    };
    let glob = Fixture::new(files()).run("glob_files", json!({"pattern":"*.tmp","mode":"count"}));
    assert_eq!(glob.content, "[glob] count 1 matches for *.tmp\n");
    for (mode, expected) in [
        (
            "matches",
            "[grep] 1 matches for literal[0-9]+\n - keep.tmp:1: literal[0-9]+\n",
        ),
        (
            "files_with_matches",
            "[grep] 1 files with matches for literal[0-9]+\n - keep.tmp\n",
        ),
        ("count", "[grep] count 1 matching lines in 1 files for literal[0-9]+\n"),
    ] {
        let grep = Fixture::new(files()).run(
            "grep_files",
            json!({"pattern":"literal[0-9]+","regex":false,"mode":mode}),
        );
        assert_eq!(grep.content, expected, "{mode}");
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_grep_with_no_head_limit_returns_at_most_one_hundred_results() {
    let files = (0..150).fold(MemoryFileSystem::new(), |files, i| {
        files.with_file(format!("/w/f{i:03}.txt"), "alpha\n")
    });
    let result = Fixture::new(files).run("grep_files", json!({"pattern":"alpha"}));
    assert!(result.is_success(), "{}", result.content);
    assert!(
        result
            .content
            .starts_with("[grep] 100 matches for alpha (showing 1-100 of 150)\n"),
        "{}",
        result.content
    );
    assert_eq!(
        result.content.lines().filter(|line| line.starts_with(" - ")).count(),
        100
    );
}

fn listing(entries: usize) -> DispatchOutcome {
    let files = (0..entries).fold(MemoryFileSystem::new(), |files, i| {
        files.with_file(format!("/w/f{i:03}.txt"), "x")
    });
    Fixture::new(files).run("list_files", json!({}))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_listing_of_exactly_the_raw_bound_has_complete_scan_coverage() {
    let result = listing(LISTING_LIMIT);
    assert!(result.is_success(), "{}", result.content);
    assert!(!result.content.contains(SCAN_NOTICE), "{}", result.content);
    assert!(result.content.contains("showing first 100"), "{}", result.content);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_listing_past_the_raw_bound_says_the_scan_was_limited_first() {
    let result = listing(LISTING_LIMIT + 1);
    assert!(result.is_success(), "{}", result.content);
    assert!(result.content.starts_with(SCAN_NOTICE), "{}", result.content);
}

fn read(bytes: Vec<u8>, arguments: serde_json::Value) -> DispatchOutcome {
    Fixture::new(MemoryFileSystem::new().with_bytes("/w/note.txt", bytes)).run("read_file", arguments)
}

fn coverage(result: &DispatchOutcome) -> Option<ReadCoverage> {
    result.memory.observations().and_then(|facts| facts.coverage)
}

fn read_hash(result: &DispatchOutcome) -> Option<ContentHash> {
    result
        .memory
        .observations()
        .and_then(|facts| facts.read.as_ref())
        .map(|read| read.content_hash)
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_file_of_exactly_the_snapshot_bound_is_hashed_as_complete() {
    let bytes = vec![b'a'; SNAPSHOT_LIMIT];
    let expected = ContentHash::of(&bytes);
    let result = read(bytes, json!({"path":"note.txt"}));
    assert!(result.is_success(), "{}", result.content);
    assert!(!result.content.contains(SNAPSHOT_NOTICE), "{}", result.content);
    assert_eq!(coverage(&result), Some(ReadCoverage::FileHashed));
    assert_eq!(read_hash(&result), Some(expected));
}

// The bound falls inside a two-byte character: the read keeps the text
// before it rather than calling the file binary, and hashes what it kept.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_character_cut_at_the_snapshot_edge_stays_text_with_partial_coverage() {
    let mut bytes = vec![b'a'; SNAPSHOT_LIMIT - 1];
    bytes.extend_from_slice("éé\nUNREAD_TAIL_MARKER\n".as_bytes());
    let result = read(bytes, json!({"path":"note.txt"}));
    assert!(result.is_success(), "{}", result.content);
    assert!(!result.content.contains("binary or non-utf8"), "{}", result.content);
    assert!(result.content.contains(SNAPSHOT_NOTICE), "{}", result.content);
    assert!(!result.content.contains("UNREAD_TAIL_MARKER"));
    assert_eq!(coverage(&result), Some(ReadCoverage::Partial));
    assert_eq!(
        read_hash(&result),
        Some(ContentHash::of(&vec![b'a'; SNAPSHOT_LIMIT - 1]))
    );
}

// A capped snapshot whose shown text is also longer than the result limit:
// the component shows only the lines that fit, says so, and still records
// the read as partial.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_capped_snapshot_clipped_to_the_result_limit_keeps_its_partial_coverage() {
    let line = format!("é{}\n", "x".repeat(1800));
    let mut bytes = line.repeat(SNAPSHOT_LIMIT / line.len() + 1).into_bytes();
    bytes.extend_from_slice(b"UNREAD_TAIL_MARKER\n");
    let result = read(bytes, json!({"path":"note.txt", "line_count":u32::MAX}));
    assert!(result.is_success(), "{}", result.content);
    assert!(result.content.len() <= OutputLimit::DEFAULT.max_bytes);
    assert!(
        result.content.contains("lines; file snapshot was capped before EOF.]"),
        "{}",
        result.content
    );
    assert!(
        result.content.starts_with("<path>note.txt</path>\n<content>\n"),
        "{}",
        result.content
    );
    assert!(!result.content.contains('\u{fffd}'));
    assert!(!result.content.contains("UNREAD_TAIL_MARKER"));
    assert_eq!(coverage(&result), Some(ReadCoverage::Partial));
}
