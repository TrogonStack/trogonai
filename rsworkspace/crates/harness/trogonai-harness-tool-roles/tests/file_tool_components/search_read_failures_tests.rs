//! A search that cannot read part of the workspace keeps what it could read
//! and says the answer is incomplete; a search that cannot read what it was
//! pointed at is an error, never an empty answer.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::json;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{FsError, OpenedRegularFile};
use trogonai_harness_tooling::DispatchOutcome;
use trogonai_harness_types::ToolStatus;
use trogonai_harness_workspace::grep::SCAN_WINDOW_BYTES;

use super::support::{Fixture, ReadHook};

const GREP_INCOMPLETE: &str = "results may be incomplete";
const GLOB_INCOMPLETE: &str = "discovery may be incomplete";
const MODES: [&str; 3] = ["matches", "files_with_matches", "count"];

fn grep(fixture: &Fixture, path: &str, mode: &str) -> DispatchOutcome {
    fixture.run("grep_files", json!({"pattern":"alpha", "path":path, "mode":mode}))
}

fn assert_incomplete(result: &DispatchOutcome, notice: &str) {
    assert!(result.is_success(), "{}", result.content);
    assert!(result.content.contains(notice), "{}", result.content);
}

fn assert_access_denied(result: &DispatchOutcome) {
    assert_eq!(result.status, ToolStatus::Error, "{}", result.content);
    assert!(result.content.contains("AccessDenied"), "{}", result.content);
    assert!(!result.content.contains("no matches"), "{}", result.content);
    assert!(!result.content.contains("secret"), "{}", result.content);
}

fn locked_beside_visible() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/locked.txt", "alpha secret\n")
        .with_refused("/w/locked.txt")
        .with_file("/w/visible.txt", "alpha visible\n")
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_unreadable_file_in_a_directory_keeps_the_readable_hits_and_marks_the_page_incomplete() {
    for (mode, expected) in [
        ("matches", "visible.txt:1: alpha visible"),
        ("files_with_matches", "[grep] 1 files with matches for alpha"),
        ("count", "[grep] count 1 matching lines in 1 files for alpha"),
    ] {
        let result = grep(&Fixture::new(locked_beside_visible()), ".", mode);
        assert_incomplete(&result, GREP_INCOMPLETE);
        assert!(result.content.contains(expected), "{mode}: {}", result.content);
        assert!(!result.content.contains("secret"), "{}", result.content);
        assert!(!result.content.contains("locked.txt"), "{}", result.content);
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_directory_whose_every_file_is_unreadable_is_not_a_complete_negative() {
    let files = MemoryFileSystem::new()
        .with_file("/w/locked.txt", "alpha secret\n")
        .with_refused("/w/locked.txt");
    for mode in MODES {
        let result = grep(&Fixture::new(files.clone()), ".", mode);
        assert_incomplete(&result, GREP_INCOMPLETE);
        assert!(!result.content.contains("secret"), "{}", result.content);
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_unreadable_named_file_is_an_error_in_every_mode() {
    let files = MemoryFileSystem::new()
        .with_file("/w/locked.txt", "alpha secret\n")
        .with_refused("/w/locked.txt");
    for mode in MODES {
        let result = grep(&Fixture::new(files.clone()), "locked.txt", mode);
        assert_access_denied(&result);
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_unreadable_search_root_is_an_error_not_an_empty_page() {
    let files = MemoryFileSystem::new()
        .with_file("/w/sub/a.txt", "alpha secret\n")
        .with_refused("/w/sub");
    for mode in MODES {
        let result = grep(&Fixture::new(files.clone()), "sub", mode);
        assert_access_denied(&result);
    }
    let result = Fixture::new(files).run("glob_files", json!({"pattern":"**/*.txt", "path":"sub"}));
    assert_access_denied(&result);
    assert!(!result.content.contains("a.txt"), "{}", result.content);
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_unreadable_subdirectory_keeps_the_other_hits_and_marks_the_page_incomplete() {
    let files = MemoryFileSystem::new()
        .with_file("/w/sub/hidden.txt", "alpha secret\n")
        .with_refused("/w/sub")
        .with_file("/w/visible.txt", "alpha visible\n");
    for mode in MODES {
        let result = grep(&Fixture::new(files.clone()), ".", mode);
        assert_incomplete(&result, GREP_INCOMPLETE);
        assert!(!result.content.contains("secret"), "{}", result.content);
    }
    let result = Fixture::new(files).run("glob_files", json!({"pattern":"**/*.txt"}));
    assert_incomplete(&result, GLOB_INCOMPLETE);
    assert!(result.content.contains("visible.txt"), "{}", result.content);
    assert!(!result.content.contains("hidden.txt"), "{}", result.content);
}

/// Serves the first scan window of `/w/flaky.txt` and fails the next.
struct FailingLaterWindow {
    reads: AtomicUsize,
}

#[async_trait]
impl ReadHook for FailingLaterWindow {
    async fn range(
        &self,
        file: &dyn OpenedRegularFile,
        path: &Path,
        offset: u64,
        limit: usize,
    ) -> Result<Vec<u8>, FsError> {
        if path == Path::new("/w/flaky.txt") {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if offset > 0 {
                return Err(FsError::Other {
                    path: path.to_path_buf(),
                    message: "PRIVATE_HOST_DETAIL".to_owned(),
                });
            }
        }
        file.read_range(offset, limit).await
    }
}

/// A file whose first scan window matches and whose second cannot be read.
fn interrupted() -> (Fixture, Arc<FailingLaterWindow>) {
    let prefix = "alpha partial candidate\n";
    let first = format!("{prefix}{}\n", "x".repeat(SCAN_WINDOW_BYTES - prefix.len() - 1));
    assert_eq!(first.len(), SCAN_WINDOW_BYTES);
    let files = MemoryFileSystem::new()
        .with_file("/w/flaky.txt", format!("{first}alpha unread tail\n"))
        .with_file("/w/visible.txt", "alpha visible\n");
    let hook = Arc::new(FailingLaterWindow {
        reads: AtomicUsize::new(0),
    });
    (Fixture::new(files).observed(hook.clone()), hook)
}

// The first window's match was found before the file failed; keeping it would
// answer from a file the search never finished reading, so it is taken back
// along with what it added to the counts and the file list.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn a_failed_later_window_takes_back_the_matches_counts_and_file_entry_it_had_found() {
    for (mode, expected) in [
        ("matches", "[grep] 1 matches for alpha"),
        ("files_with_matches", " - visible.txt\n"),
        ("count", "[grep] count 1 matching lines in 1 files for alpha"),
    ] {
        let (fixture, hook) = interrupted();
        let result = grep(&fixture, ".", mode);
        assert_eq!(hook.reads.load(Ordering::SeqCst), 2, "{mode}");
        assert_incomplete(&result, GREP_INCOMPLETE);
        assert!(result.content.contains(expected), "{mode}: {}", result.content);
        assert!(!result.content.contains("flaky.txt"), "{}", result.content);
        assert!(!result.content.contains("partial candidate"));
        assert!(!result.content.contains("PRIVATE_HOST_DETAIL"));
    }
}
