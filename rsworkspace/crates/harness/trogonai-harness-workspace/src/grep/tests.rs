use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::fs::{FileSystem, Metadata};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_types::FileIdentity;

use super::*;
use crate::repository::fixture::{HashFormat, TestEntry, build_index, with_git_dir};

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").expect("a static absolute root")
}

fn walking(files: MemoryFileSystem) -> GrepSearch<'static> {
    GrepSearch::new(FileDiscovery::new(Arc::new(files)))
}

fn matches_at(search: &GrepSearch, at: &str, query: &GrepQuery) -> GrepMatches {
    block_on(search.directory_matches(
        &root(),
        Path::new(at),
        query,
        &DiscoveryOptions::new(),
        &CancelToken::new(),
    ))
    .expect("the search answered")
}

fn counts_at(search: &GrepSearch, at: &str, query: &GrepQuery) -> GrepCounts {
    block_on(search.directory_counts(
        &root(),
        Path::new(at),
        query,
        &DiscoveryOptions::new(),
        &CancelToken::new(),
    ))
    .expect("the search answered")
}

fn located(found: &GrepMatches) -> Vec<(String, usize, String)> {
    found
        .matches
        .iter()
        .map(|one| (one.path.display().to_string(), one.line.get(), one.text.clone()))
        .collect()
}

fn one(path: &str, line: usize, text: &str) -> (String, usize, String) {
    (path.to_owned(), line, text.to_owned())
}

#[test]
fn a_walk_finds_a_literal_line_and_says_where_it_is() {
    let files = MemoryFileSystem::new()
        .with_file("/w/src/main.rs", "fn main() {}\nlet needle = 1;\n")
        .with_file("/w/src/other.rs", "nothing here\n");

    let found = matches_at(&walking(files), "/w", &GrepQuery::new("needle"));

    assert_eq!(located(&found), [one("/w/src/main.rs", 2, "let needle = 1;")]);
    assert!(found.truncated.is_none());
    assert_eq!(found.candidates.count, 2);
}

#[test]
fn a_case_insensitive_search_matches_a_line_the_literal_one_does_not() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "NEEDLE here\n");

    assert!(
        matches_at(&walking(files.clone()), "/w", &GrepQuery::new("needle"))
            .matches
            .is_empty()
    );
    assert_eq!(
        matches_at(&walking(files), "/w", &GrepQuery::new("needle").ignoring_case())
            .matches
            .len(),
        1
    );
}

#[test]
fn an_include_pattern_narrows_which_files_are_read() {
    let files = MemoryFileSystem::new()
        .with_file("/w/keep.zig", "needle kept\n")
        .with_file("/w/skip.txt", "needle skipped\n");

    let found = matches_at(
        &walking(files),
        "/w",
        &GrepQuery::new("needle").within(PathGlob::compile("*.zig").expect("a valid pattern")),
    );

    assert_eq!(located(&found), [one("/w/keep.zig", 1, "needle kept")]);
}

#[test]
fn a_file_that_is_not_text_is_skipped_whole() {
    let files = MemoryFileSystem::new()
        .with_file("/w/binary.txt", "needle\u{0}binary\n")
        .with_file("/w/text.txt", "needle text\n");

    let found = matches_at(&walking(files), "/w", &GrepQuery::new("needle"));

    assert_eq!(
        located(&found),
        [one("/w/text.txt", 1, "needle text")],
        "the matching line reads cleanly and the bytes around it do not"
    );
}

#[test]
fn a_match_far_into_a_large_file_is_found() {
    let mut content = format!("{}\n", "x".repeat(99)).repeat(3000);
    content.push_str("needle late\n");
    assert!(content.len() > 290 * 1024);
    let files = MemoryFileSystem::new()
        .with_file("/w/small.txt", "needle small\n")
        .with_file("/w/large.txt", &content);

    let found = matches_at(&walking(files.clone()), "/w", &GrepQuery::new("needle"));
    let counted = counts_at(&walking(files), "/w", &GrepQuery::new("needle"));

    assert_eq!(
        located(&found),
        [
            one("/w/large.txt", 3001, "needle late"),
            one("/w/small.txt", 1, "needle small"),
        ],
        "a file of any size is searched, not skipped as too large"
    );
    assert_eq!(counted.matching_lines, 2);
    assert_eq!(counted.matching_files, 2);
}

fn file_matches_at(search: &GrepSearch, path: &str, query: &GrepQuery) -> GrepMatches {
    block_on(search.file_matches(&root(), Path::new(path), query, &CancelToken::new())).expect("the search answered")
}

fn file_counts_at(search: &GrepSearch, path: &str, query: &GrepQuery) -> GrepCounts {
    block_on(search.file_counts(&root(), Path::new(path), query, &CancelToken::new())).expect("the search answered")
}

#[test]
fn a_regular_expression_matches_lines_a_literal_would_not() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "let value_1 = 1;\nlet other = 2;\nVALUE_22\n");
    let search = walking(files);

    let pattern = GrepQuery::regex(r"value_\d+", false).expect("a valid pattern");
    assert_eq!(
        located(&matches_at(&search, "/w", &pattern)),
        vec![one("/w/a.txt", 1, "let value_1 = 1;")]
    );

    let folded = GrepQuery::regex(r"value_\d+", true).expect("a valid pattern");
    assert_eq!(matches_at(&search, "/w", &folded).matches.len(), 2);
    assert_eq!(counts_at(&search, "/w", &folded).matching_lines, 2);
}

#[test]
fn a_regular_expression_that_does_not_compile_or_is_too_large_is_refused() {
    assert!(GrepQuery::regex("(", false).is_err());
    assert!(GrepQuery::regex(r"\w{1000}{1000}", false).is_err());
}

#[test]
fn a_needle_split_across_the_windows_of_one_long_line_is_found() {
    let line = format!(
        "{}needle{}",
        "a".repeat(SCAN_WINDOW_BYTES - 3),
        "b".repeat(2 * SCAN_WINDOW_BYTES)
    );
    let files = MemoryFileSystem::new().with_file("/w/long.txt", format!("{line}\nshort needle\n"));
    let search = walking(files);

    for query in [GrepQuery::new("needle"), GrepQuery::new("NEEDLE").ignoring_case()] {
        let found = file_matches_at(&search, "/w/long.txt", &query);
        let lines: Vec<usize> = found.matches.iter().map(|found| found.line.get()).collect();
        assert_eq!(lines, [1, 2], "a needle straddling a window edge is still on its line");
        assert_eq!(
            found.matches[0].text,
            line[..SCAN_WINDOW_BYTES],
            "a long line keeps only its start, however long it runs"
        );
        assert_eq!(file_counts_at(&search, "/w/long.txt", &query).matching_lines, 2);
    }

    let longer = file_matches_at(&search, "/w/long.txt", &GrepQuery::new("needleb"));
    assert_eq!(
        longer.matches.len(),
        1,
        "the carry reaches past the edge into the next window"
    );
    let absent = file_matches_at(&search, "/w/long.txt", &GrepQuery::new("needles"));
    assert!(absent.matches.is_empty());
}

#[test]
fn a_character_cut_by_a_window_edge_is_still_text() {
    let content = format!("{}\nbé needle\n", "a".repeat(SCAN_WINDOW_BYTES - 3));
    assert!(!content.is_char_boundary(SCAN_WINDOW_BYTES));
    let search = walking(MemoryFileSystem::new().with_file("/w/cut.txt", content));

    let found = file_matches_at(&search, "/w/cut.txt", &GrepQuery::new("needle"));

    assert_eq!(located(&found), [one("/w/cut.txt", 2, "bé needle")]);
}

#[test]
fn a_file_ending_on_a_window_edge_has_every_line_read() {
    let content = format!("{}needle\n", "a".repeat(SCAN_WINDOW_BYTES - 7));
    assert_eq!(content.len(), SCAN_WINDOW_BYTES);
    let search = walking(MemoryFileSystem::new().with_file("/w/edge.txt", content));

    let found = file_matches_at(&search, "/w/edge.txt", &GrepQuery::new("needle"));
    let counted = file_counts_at(&search, "/w/edge.txt", &GrepQuery::new(""));

    assert_eq!(found.matches.len(), 1);
    assert_eq!(found.matches[0].line.get(), 1);
    assert_eq!(
        counted.matching_lines, 2,
        "the empty line after the final newline is a line"
    );
}

#[test]
fn a_file_found_not_to_be_text_late_takes_back_its_early_matches() {
    let filler = format!("{}\n", "x".repeat(99)).repeat(1400);
    let files = MemoryFileSystem::new()
        .with_file("/w/a-clean.txt", "needle clean\n")
        .with_file("/w/b-nul.txt", format!("needle early\n{filler}late\u{0}\n"));
    block_on(files.write(
        Path::new("/w/c-invalid.txt"),
        &[format!("needle early\n{filler}").as_bytes(), b"late \xff\n"].concat(),
    ))
    .expect("the memory filesystem takes a write");
    let search = walking(files);

    let found = matches_at(&search, "/w", &GrepQuery::new("needle"));
    let counted = counts_at(&search, "/w", &GrepQuery::new("needle"));

    assert_eq!(
        located(&found),
        [one("/w/a-clean.txt", 1, "needle clean")],
        "bytes that are not text two windows in still keep the whole file out"
    );
    assert_eq!(counted.matching_lines, 1);
    assert_eq!(counted.matching_files, 1);
    for named in ["/w/b-nul.txt", "/w/c-invalid.txt"] {
        assert!(
            file_matches_at(&search, named, &GrepQuery::new("needle"))
                .matches
                .is_empty()
        );
        assert_eq!(
            file_counts_at(&search, named, &GrepQuery::new("needle")).matching_lines,
            0
        );
    }
}

#[test]
fn a_file_root_reads_an_include_with_a_slash_against_its_workspace_path() {
    let search = walking(MemoryFileSystem::new().with_file("/w/src/main.rs", "needle\n"));
    let within = |pattern: &str| GrepQuery::new("needle").within(PathGlob::compile(pattern).expect("a valid pattern"));

    for pattern in ["src/*.rs", "src/main.rs", "**/main.rs", "main.rs"] {
        let found = file_matches_at(&search, "/w/src/main.rs", &within(pattern));
        assert_eq!(found.matches.len(), 1, "{pattern} covers src/main.rs");
        assert_eq!(
            file_counts_at(&search, "/w/src/main.rs", &within(pattern)).matching_files,
            1
        );
    }
    for pattern in ["lib/*.rs", "*/src/*.rs", "*.ts"] {
        let found = file_matches_at(&search, "/w/src/main.rs", &within(pattern));
        assert!(found.matches.is_empty(), "{pattern} does not cover src/main.rs");
        assert_eq!(found.candidates.count, 0);
    }
}

/// A filesystem where one name is a pipe nobody writes to.
///
/// Reading it waits forever, which is what a blocking open of a FIFO does
/// until a writer appears.
struct PipeAt {
    files: MemoryFileSystem,
    pipe: PathBuf,
}

impl PipeAt {
    fn new(files: MemoryFileSystem, pipe: &str) -> Self {
        Self {
            files: files.with_file(pipe, ""),
            pipe: PathBuf::from(pipe),
        }
    }

    async fn wait_for_a_writer(&self, path: &Path) {
        if path == self.pipe {
            std::future::pending::<()>().await;
        }
    }
}

#[async_trait]
impl FileSystem for PipeAt {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.wait_for_a_writer(path).await;
        self.files.read(path).await
    }

    async fn read_prefix(&self, path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        self.wait_for_a_writer(path).await;
        self.files.read_prefix(path, limit).await
    }

    async fn read_prefix_bounded(
        &self,
        path: &Path,
        limit: trogonai_harness_host::FileReadLimit,
    ) -> Result<Vec<u8>, FsError> {
        self.wait_for_a_writer(path).await;
        self.files.read_prefix_bounded(path, limit).await
    }

    async fn read_range(&self, path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
        self.wait_for_a_writer(path).await;
        self.files.read_range(path, offset, len).await
    }

    async fn read_range_bounded(&self, path: &Path, offset: u64, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.wait_for_a_writer(path).await;
        self.files.read_range_bounded(path, offset, limit).await
    }

    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        self.files.write(path, contents).await
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        if path == self.pipe {
            return Ok(Metadata {
                is_dir: false,
                is_file: false,
                len: 0,
                modified: None,
            });
        }
        self.files.metadata(path).await
    }

    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.files.read_dir(path).await
    }

    async fn read_dir_bounded(
        &self,
        path: &Path,
        limit: trogonai_harness_host::DirectoryEntryLimit,
    ) -> Result<trogonai_harness_host::DirectoryBatch, FsError> {
        self.files.read_dir_bounded(path, limit).await
    }

    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        self.files.remove(path).await
    }

    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        self.files.remove_dir(path).await
    }

    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        self.files.create_dir_all(path).await
    }

    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        self.files.rename(from, to).await
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.files.canonicalize(path).await
    }

    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.files.read_link(path).await
    }

    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.files.entry_identity(path).await
    }
}

#[test]
fn a_pipe_in_the_walk_is_skipped_without_waiting_for_a_writer() {
    let files = PipeAt::new(
        MemoryFileSystem::new().with_file("/w/docs/real.txt", "needle real\n"),
        "/w/docs/pipe.txt",
    );
    let search = GrepSearch::new(FileDiscovery::new(Arc::new(files)));
    let (answered, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let found = matches_at(&search, "/w", &GrepQuery::new("needle"));
        let counted = counts_at(&search, "/w", &GrepQuery::new("needle"));
        let _ = answered.send((found, counted));
    });

    let (found, counted) = answer
        .recv_timeout(Duration::from_secs(5))
        .expect("a pipe with no writer must not hold the search");

    assert_eq!(located(&found), [one("/w/docs/real.txt", 1, "needle real")]);
    assert_eq!(counted.matching_lines, 1);
}

#[test]
fn collecting_stops_at_the_cap_and_says_that_it_did() {
    let mut content = String::new();
    for _ in 0..=COLLECTION_CAP {
        content.push_str("needle\n");
    }
    let files = MemoryFileSystem::new().with_file("/w/many.txt", &content);

    let found = matches_at(&walking(files), "/w", &GrepQuery::new("needle"));

    assert_eq!(found.matches.len(), COLLECTION_CAP);
    assert_eq!(found.truncated, Some(TruncatedReason::CollectionCap));
}

#[test]
fn a_link_out_of_the_workspace_is_not_read_because_a_walk_found_it() {
    let files = MemoryFileSystem::new()
        .with_file("/w/target/inside.txt", "needle inside\n")
        .with_file("/outside/secret.txt", "needle outside\n")
        .with_link("/w/links/inside.txt", "/w/target/inside.txt")
        .with_link("/w/links/outside.txt", "/outside/secret.txt");

    let found = matches_at(&walking(files), "/w/links", &GrepQuery::new("needle"));

    assert_eq!(
        located(&found),
        [one("/w/links/inside.txt", 1, "needle inside")],
        "a link is read through, and only while it stays inside"
    );
}

#[test]
fn a_file_named_outright_is_read_through_its_link() {
    let files = MemoryFileSystem::new()
        .with_file("/outside/secret.txt", "needle outside\n")
        .with_link("/w/named.txt", "/outside/secret.txt");
    let search = walking(files);

    let found = block_on(search.file_matches(
        &root(),
        Path::new("/w/named.txt"),
        &GrepQuery::new("needle"),
        &CancelToken::new(),
    ))
    .expect("the search answered");

    assert_eq!(
        located(&found),
        [one("/w/named.txt", 1, "needle outside")],
        "whoever resolved this name is the one that decided it may be read"
    );
}

#[test]
fn a_file_root_the_include_pattern_excludes_is_not_read() {
    let files = MemoryFileSystem::new().with_file("/w/skip.txt", "needle\n");
    let search = walking(files);

    let found = block_on(search.file_matches(
        &root(),
        Path::new("/w/skip.txt"),
        &GrepQuery::new("needle").within(PathGlob::compile("*.zig").expect("a valid pattern")),
        &CancelToken::new(),
    ))
    .expect("the search answered");

    assert!(found.matches.is_empty());
    assert_eq!(
        found.candidates.count, 0,
        "a file the pattern excludes was never a candidate"
    );
}

#[test]
fn counting_reports_lines_and_the_files_holding_them() {
    let files = MemoryFileSystem::new()
        .with_file("/w/a.txt", "needle\nneedle\nno\n")
        .with_file("/w/b.txt", "needle\n")
        .with_file("/w/c.txt", "nothing\n");

    let counted = counts_at(&walking(files), "/w", &GrepQuery::new("needle"));

    assert_eq!(counted.matching_lines, 3);
    assert_eq!(counted.matching_files, 2);
    assert_eq!(counted.candidates.count, 3);
}

#[test]
fn counting_one_file_reports_it_once_however_often_it_matches() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "needle\nneedle\n");
    let search = walking(files);

    let counted = block_on(search.file_counts(
        &root(),
        Path::new("/w/a.txt"),
        &GrepQuery::new("needle"),
        &CancelToken::new(),
    ))
    .expect("the search answered");

    assert_eq!(counted.matching_lines, 2);
    assert_eq!(counted.matching_files, 1);
}

#[test]
fn a_repository_search_reads_what_git_would_list() {
    let index = build_index(2, HashFormat::Sha1, &[TestEntry::file("dist/keep.txt")], b"");
    let files = with_git_dir(MemoryFileSystem::new(), "/w/.git")
        .with_bytes("/w/.git/index", index)
        .with_file("/w/.gitignore", "dist/\n")
        .with_file("/w/dist/keep.txt", "needle kept\n")
        .with_file("/w/dist/built.txt", "needle built\n")
        .with_file("/w/.github/ci.yml", "needle hidden\n")
        .with_file("/w/new.txt", "needle new\n");

    let found = matches_at(&walking(files), "/w", &GrepQuery::new("needle"));

    assert_eq!(
        located(&found),
        [
            one("/w/.github/ci.yml", 1, "needle hidden"),
            one("/w/dist/keep.txt", 1, "needle kept"),
            one("/w/new.txt", 1, "needle new"),
        ],
        "a tracked file is searched even when a pattern matches it, an ignored one is not"
    );
}

#[test]
fn a_directory_the_project_ignores_is_still_searched_when_it_was_asked_for() {
    let files = with_git_dir(MemoryFileSystem::new(), "/w/.git")
        .with_file("/w/.gitignore", "node_modules/\n")
        .with_file("/w/node_modules/pkg/ignored.txt", "needle ignored\n");

    let found = matches_at(&walking(files), "/w/node_modules/pkg", &GrepQuery::new("needle"));

    assert_eq!(
        located(&found),
        [one("/w/node_modules/pkg/ignored.txt", 1, "needle ignored")],
        "the caller named a directory the project ignores"
    );
}

#[test]
fn an_empty_needle_matches_every_line() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "any line");

    let found = matches_at(&walking(files), "/w", &GrepQuery::new(""));

    assert_eq!(located(&found), [one("/w/a.txt", 1, "any line")]);
}

#[test]
fn a_cancelled_search_stops_before_it_reads_anything() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let search = walking(MemoryFileSystem::new().with_file("/w/a.txt", "needle\n"));

    let error = block_on(search.directory_matches(
        &root(),
        Path::new("/w"),
        &GrepQuery::new("needle"),
        &DiscoveryOptions::new(),
        &cancel,
    ))
    .expect_err("a cancelled search does not answer");

    assert!(matches!(error, GrepError::Cancelled));
}

#[test]
fn a_search_root_that_is_not_absolute_is_refused() {
    let search = walking(MemoryFileSystem::new());

    let error = block_on(search.directory_matches(
        &root(),
        Path::new("relative/dir"),
        &GrepQuery::new("needle"),
        &DiscoveryOptions::new(),
        &CancelToken::new(),
    ))
    .expect_err("a relative root is not a root");

    assert!(matches!(error, GrepError::SearchRoot(_)));
}

#[test]
fn every_match_in_one_file_shares_the_path_it_was_found_in() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "needle\nneedle\n");

    let found = matches_at(&walking(files), "/w", &GrepQuery::new("needle"));

    assert_eq!(found.matches.len(), 2);
    assert!(
        Arc::ptr_eq(&found.matches[0].path, &found.matches[1].path),
        "what a search retains scales with the matches it found, not the bytes it read"
    );
}

#[test]
fn a_line_number_counts_from_one() {
    assert_eq!(LineNumber::first().get(), 1);
    assert_eq!(LineNumber::first().next().get(), 2);
    assert_eq!(LineNumber::new(0), None);
    assert_eq!(LineNumber::new(7).map(LineNumber::get), Some(7));
}
