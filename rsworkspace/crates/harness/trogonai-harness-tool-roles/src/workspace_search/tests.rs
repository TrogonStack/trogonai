use std::fs;
use std::task::Poll;

use super::*;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use trogonai_harness_host::FileDescriptorLimit as _;

use crate::workspace_files::{MutationTarget, Precondition, WorkspaceChange, WorkspaceFileError, WorkspaceFileLimits};

struct Temp(PathBuf);

impl Temp {
    fn new(label: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let base = std::env::temp_dir().join(format!("trogonai-search-unit-{label}-{stamp}"));
        fs::create_dir_all(base.join("ws")).expect("root");
        Self(base)
    }

    fn ws(&self) -> PathBuf {
        self.0.join("ws")
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.ws().join(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        fs::write(path, text).expect("file");
    }

    fn files(&self) -> WorkspaceFiles {
        let mut files = WorkspaceFiles::new(WorkspaceFileLimits::default(), |_| true);
        files.admit("main", self.ws()).expect("admitted");
        files
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn grep(text: &str) -> SearchQuery {
    SearchQuery::Grep(GrepPattern {
        text: text.to_owned(),
        regular_expression: false,
        case_insensitive: false,
    })
}

fn input(query: SearchQuery) -> SearchInput {
    SearchInput {
        workspace_id: "main".to_owned(),
        relative_path: String::new(),
        query,
        glob_filter: None,
        max_result_bytes: 64 * 1024,
        cursor: None,
        max_entries: 100,
        grep: GrepOptions::default(),
    }
}

fn shaped(query: SearchQuery, mode: OutputMode, context_lines: u32, offset: u32) -> SearchInput {
    SearchInput {
        grep: GrepOptions {
            mode,
            context_lines,
            offset,
        },
        ..input(query)
    }
}

async fn run(files: &WorkspaceFiles, input: SearchInput) -> Result<SearchPageResult, WorkspaceSearchError> {
    files.prepare_search(input)?.run().await
}

fn paths(page: &SearchPageResult) -> Vec<&str> {
    page.hits.iter().map(|hit| hit.path.as_str()).collect()
}

fn candidate_input() -> SearchInput {
    input(SearchQuery::Candidates)
}

#[tokio::test]
async fn context_omitted_by_the_page_byte_limit_is_reported_as_incomplete() {
    let temp = Temp::new("context-byte-limit");
    temp.write("a.txt", &format!("{}\nhit\n{}\n", "a".repeat(64), "b".repeat(64)));
    let files = temp.files();
    let mut request = shaped(grep("hit"), OutputMode::Matches, 1, 0);
    request.max_result_bytes = 80;
    let result = run(&files, request).await.expect("bounded page");
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.hits[0].excerpt.as_deref(), Some("hit"));
    assert!(result.incomplete, "omitted requested context must be disclosed");
    assert!(result.truncated);
    assert!(result.next.is_none(), "there are no additional matching lines");
}

#[tokio::test]
async fn semantic_queries_are_refused_as_unsupported() {
    let temp = Temp::new("unsupported");
    let files = temp.files();
    assert_eq!(
        run(&files, input(SearchQuery::Semantic("x".to_owned())))
            .await
            .unwrap_err(),
        WorkspaceSearchError::Unsupported
    );
    let bad = SearchQuery::Grep(GrepPattern {
        text: "(".to_owned(),
        regular_expression: true,
        case_insensitive: false,
    });
    assert_eq!(
        run(&files, input(bad)).await.unwrap_err(),
        WorkspaceSearchError::Unsupported
    );
}

#[tokio::test]
async fn candidates_list_filtered_paths_without_reading_file_contents() {
    let temp = Temp::new("candidates");
    temp.write("a.rs", "not read");
    temp.write("sub/b.rs", "not read");
    temp.write("sub/c.txt", "not read");
    temp.write("node_modules/x/d.rs", "not read");
    let files = temp.files();
    let mut request = candidate_input();
    request.glob_filter = Some("*.rs".to_owned());

    let page = run(&files, request).await.expect("bounded candidates");

    assert_eq!(paths(&page), ["a.rs", "sub/b.rs"]);
    assert!(page.hits.iter().all(|hit| hit.line.is_none() && hit.excerpt.is_none()));
    assert!(!page.truncated && !page.incomplete && page.next.is_none());
    assert_eq!(files.open_file_count(), 0, "candidate listing reads no file contents");
}

#[tokio::test]
async fn candidates_page_deterministically_and_refuse_a_rebound_cursor() {
    let temp = Temp::new("candidate-pages");
    for index in 0..5 {
        temp.write(&format!("f{index}.txt"), "not read");
    }
    let files = temp.files();
    let mut first = candidate_input();
    first.glob_filter = Some("*.txt".to_owned());
    first.max_entries = 2;

    let first_page = run(&files, first.clone()).await.expect("first candidate page");
    assert_eq!(paths(&first_page), ["f0.txt", "f1.txt"]);
    assert_eq!(first_page.window, ResultWindow { start: 0, total: 5 });
    let cursor = first_page.next.expect("more candidates remain");

    let mut second = first.clone();
    second.cursor = Some(cursor.clone());
    let second_page = run(&files, second).await.expect("second candidate page");
    assert_eq!(paths(&second_page), ["f2.txt", "f3.txt"]);
    assert_eq!(second_page.window, ResultWindow { start: 2, total: 5 });
    assert!(second_page.next.is_some());

    let mut rebound = first;
    rebound.cursor = Some(cursor);
    rebound.glob_filter = Some("*.rs".to_owned());
    assert_eq!(
        run(&files, rebound).await.unwrap_err(),
        WorkspaceSearchError::InvalidCursor
    );
}

#[tokio::test]
async fn candidates_stop_at_the_candidate_cap_and_disclose_the_gap() {
    let temp = Temp::new("candidate-cap");
    for index in 0..5 {
        temp.write(&format!("f{index}.txt"), "not read");
    }
    let files = temp.files().with_search_limits(WorkspaceSearchLimits {
        candidates: 3,
        page_entries: 2,
        ..WorkspaceSearchLimits::default()
    });

    let first = run(&files, candidate_input()).await.expect("first page");
    assert_eq!(paths(&first), ["f0.txt", "f1.txt"]);
    assert!(first.next.is_some());
    assert!(first.incomplete, "the candidate cap must be disclosed");
    let cursor = first.next.expect("a second page remains");

    let mut second = candidate_input();
    second.cursor = Some(cursor);
    let second = run(&files, second).await.expect("second page");
    assert_eq!(paths(&second), ["f2.txt"]);
    assert_eq!(second.window, ResultWindow { start: 2, total: 3 });
    assert!(second.incomplete && second.next.is_none());
}

#[test]
fn a_wit_candidates_request_maps_to_the_host_and_ignores_grep_shaping() {
    let temp = Temp::new("candidate-wit");
    temp.write("a.rs", "not read");
    let files = temp.files();
    let request = wit_search::SearchRequest {
        root: wit_types::WorkspacePath {
            workspace_id: "main".to_owned(),
            relative_path: String::new(),
        },
        query: wit_search::Query::Candidates,
        glob_filter: Some("*.rs".to_owned()),
        max_result_bytes: 1024,
        page: wit_types::PageRequest {
            cursor: None,
            max_entries: 2,
        },
        grep_options: Some(wit_search::GrepOptions {
            mode: wit_search::OutputMode::Count,
            context_lines: 9,
            offset: 9,
        }),
    };

    let mapped = input_from_wit(request);
    assert!(matches!(mapped.query, SearchQuery::Candidates));
    assert_eq!(mapped.glob_filter.as_deref(), Some("*.rs"));
    let prepared = files.prepare_search(mapped).expect("candidate query prepares");
    assert!(matches!(prepared.prepared, Prepared::Candidates));
    assert_eq!(prepared.mode, OutputMode::Matches);
    assert_eq!(prepared.context_lines, 0);
    assert_eq!(prepared.offset, 0);
}

fn approved_directory(path: &Path) -> trogonai_harness_contracts::permission::ApprovedReadTarget {
    use trogonai_harness_contracts::permission::{HeldReadResource, ResolvedReadTarget};
    use trogonai_harness_host::{Child, Directory, DirectoryTree};
    use trogonai_harness_host_native::NativeDirectoryTree;

    let canonical = fs::canonicalize(path).expect("canonical outside root");
    let mut directory = futures_executor::block_on(NativeDirectoryTree::new().root()).expect("filesystem root");
    for component in canonical.components().skip(1) {
        let name = component.as_os_str().to_str().expect("utf-8 path");
        directory = match futures_executor::block_on(directory.open_child(name)).expect("open child") {
            Child::Directory(directory) => directory,
            Child::SymLink => panic!("canonical path passes through a link"),
        };
    }
    let directory: Arc<dyn Directory> = Arc::from(directory);
    let identity = futures_executor::block_on(directory.identity()).expect("directory identity");
    trogonai_harness_contracts::permission::ApprovedReadTarget::new(
        ResolvedReadTarget {
            canonical_path: canonical,
            identity,
        },
        HeldReadResource::Directory(directory),
    )
}

#[tokio::test]
async fn candidates_use_only_an_approved_search_root_and_cannot_mutate_it() {
    let temp = Temp::new("candidate-target");
    temp.write("inside.txt", "not read");
    let outside = temp.0.join("outside");
    fs::create_dir_all(outside.join("below")).expect("outside root");
    fs::write(outside.join("top.txt"), "not read").expect("outside file");
    fs::write(outside.join("below/child.txt"), "not read").expect("outside child");
    let mut files = temp.files();
    files
        .admit_search_target("external", &approved_directory(&outside))
        .expect("search root admitted");

    let mut request = candidate_input();
    request.workspace_id = "external".to_owned();
    request.relative_path = ".".to_owned();
    let page = run(&files, request).await.expect("approved candidates");
    assert_eq!(paths(&page), ["below/child.txt", "top.txt"]);
    assert!(!paths(&page).contains(&"inside.txt"));

    let mut read_only = temp.files();
    read_only
        .admit_target("read-only", &approved_directory(&outside))
        .expect("read target admitted");
    let mut denied = candidate_input();
    denied.workspace_id = "read-only".to_owned();
    denied.relative_path = ".".to_owned();
    assert_eq!(
        run(&read_only, denied).await.unwrap_err(),
        WorkspaceSearchError::File(WorkspaceFileError::PermissionDenied)
    );

    for path in [".", "top.txt", "below/child.txt"] {
        assert_eq!(
            files.open("external", path).err(),
            Some(WorkspaceFileError::EscapedRoot),
            "{path}"
        );
        assert_eq!(
            files.stat("external", path).err(),
            Some(WorkspaceFileError::EscapedRoot),
            "{path}"
        );
    }
    assert!(files.entries("external", ".", 10).is_err());
    let change = WorkspaceChange::Write {
        target: MutationTarget {
            workspace_id: "external".to_owned(),
            relative_path: "top.txt".to_owned(),
            expected: Precondition::Absent,
        },
        bytes: b"planted".to_vec(),
    };
    assert_eq!(files.stage(change).err(), Some(WorkspaceFileError::Denied));
}

#[tokio::test]
async fn grep_serves_literal_regex_case_and_glob_filter_over_a_directory_or_file() {
    let temp = Temp::new("grep");
    temp.write("a.rs", "Alpha 1\nbeta\n");
    temp.write("sub/b.txt", "alpha 22\n");
    let files = temp.files();

    let literal = run(&files, input(grep("Alpha"))).await.unwrap();
    assert_eq!(paths(&literal), ["a.rs"]);
    assert_eq!(literal.hits[0].line, Some(1));
    assert_eq!(literal.hits[0].excerpt.as_deref(), Some("Alpha 1"));
    assert!(!literal.truncated && literal.next.is_none());

    let folded = SearchQuery::Grep(GrepPattern {
        text: "alpha".to_owned(),
        regular_expression: false,
        case_insensitive: true,
    });
    assert_eq!(run(&files, input(folded.clone())).await.unwrap().hits.len(), 2);

    let mut filtered = input(folded);
    filtered.glob_filter = Some("*.txt".to_owned());
    assert_eq!(paths(&run(&files, filtered).await.unwrap()), ["sub/b.txt"]);

    let regex = SearchQuery::Grep(GrepPattern {
        text: r"alpha \d{2}".to_owned(),
        regular_expression: true,
        case_insensitive: false,
    });
    assert_eq!(paths(&run(&files, input(regex)).await.unwrap()), ["sub/b.txt"]);

    let mut one_file = input(grep("beta"));
    one_file.relative_path = "a.rs".to_owned();
    assert_eq!(paths(&run(&files, one_file).await.unwrap()), ["a.rs"]);
}

#[tokio::test]
async fn glob_lists_paths_below_the_search_root_and_skips_ignored_directories() {
    let temp = Temp::new("glob");
    temp.write("a.rs", "");
    temp.write("sub/b.rs", "");
    temp.write("sub/c.txt", "");
    temp.write("node_modules/x/d.rs", "");
    let files = temp.files();

    let all = run(&files, input(SearchQuery::Glob("**/*.rs".to_owned())))
        .await
        .unwrap();
    assert_eq!(paths(&all), ["a.rs", "sub/b.rs"]);
    assert!(all.hits.iter().all(|hit| hit.line.is_none()));

    let mut scoped = input(SearchQuery::Glob("*.rs".to_owned()));
    scoped.relative_path = "sub".to_owned();
    assert_eq!(paths(&run(&files, scoped).await.unwrap()), ["sub/b.rs"]);

    let mut on_file = input(SearchQuery::Glob("*".to_owned()));
    on_file.relative_path = "a.rs".to_owned();
    assert_eq!(paths(&run(&files, on_file).await.unwrap()), ["a.rs"]);
}

#[tokio::test]
async fn a_glob_over_a_file_matches_its_name_against_the_whole_pattern() {
    let temp = Temp::new("glob-file");
    temp.write("sub/b.rs", "b\n");
    let files = temp.files();
    let on = |pattern: &str| {
        let mut request = input(SearchQuery::Glob(pattern.to_owned()));
        request.relative_path = "sub/b.rs".to_owned();
        request
    };

    assert_eq!(paths(&run(&files, on("*.rs")).await.unwrap()), ["sub/b.rs"]);
    let missed = run(&files, on("*.zig")).await.unwrap();
    assert!(missed.hits.is_empty() && !missed.truncated, "{missed:?}");
    let counted = run(
        &files,
        SearchInput {
            grep: GrepOptions {
                mode: OutputMode::Count,
                ..GrepOptions::default()
            },
            ..on("b.*")
        },
    )
    .await
    .unwrap();
    assert_eq!(counted.counts.map(|counts| counts.matching_files), Some(1));
}

#[tokio::test]
async fn a_glob_walks_from_its_fixed_prefix_and_an_absent_prefix_matches_nothing() {
    let temp = Temp::new("glob-base");
    temp.write("src/a.rs", "a\n");
    temp.write("src/deep/b.rs", "b\n");
    temp.write("other/c.rs", "c\n");
    temp.write("top.rs", "t\n");
    let files = temp.files();

    let walked = run(&files, input(SearchQuery::Glob("src/**/*.rs".to_owned())))
        .await
        .unwrap();
    assert_eq!(paths(&walked), ["src/a.rs", "src/deep/b.rs"]);
    let literal = run(&files, input(SearchQuery::Glob("src/a.rs".to_owned())))
        .await
        .unwrap();
    assert_eq!(paths(&literal), ["src/a.rs"]);
    for absent in ["missing/*.rs", "top.rs/*.rs"] {
        let page = run(&files, input(SearchQuery::Glob(absent.to_owned()))).await.unwrap();
        assert!(page.hits.is_empty() && !page.incomplete, "{absent}: {page:?}");
    }
    assert_eq!(
        run(&files, input(SearchQuery::Glob("../*.rs".to_owned()))).await.err(),
        Some(WorkspaceSearchError::File(WorkspaceFileError::EscapedRoot))
    );
}

#[tokio::test]
async fn a_glob_count_is_exact_past_the_cap_on_kept_paths() {
    let temp = Temp::new("glob-count");
    for index in 0..5 {
        temp.write(&format!("f{index}.rs"), "x\n");
    }
    temp.write("skip.txt", "x\n");
    let files = temp.files().with_search_limits(WorkspaceSearchLimits {
        collected_matches: 2,
        ..WorkspaceSearchLimits::default()
    });

    let counted = run(
        &files,
        shaped(SearchQuery::Glob("*.rs".to_owned()), OutputMode::Count, 0, 0),
    )
    .await
    .unwrap();

    assert!(counted.hits.is_empty());
    assert!(!counted.incomplete, "{counted:?}");
    assert_eq!(
        counted.counts,
        Some(MatchCounts {
            matching_lines: 5,
            matching_files: 5,
        })
    );
    let listed = run(&files, input(SearchQuery::Glob("*.rs".to_owned()))).await.unwrap();
    assert_eq!(listed.hits.len(), 2);
    assert!(listed.incomplete, "the listing stopped at the cap: {listed:?}");
}

#[tokio::test]
async fn a_file_the_users_global_excludes_file_ignores_is_not_a_candidate() {
    let temp = Temp::new("global-ignore");
    for directory in [".git/objects", ".git/refs"] {
        fs::create_dir_all(temp.ws().join(directory)).unwrap();
    }
    fs::write(temp.ws().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    temp.write("kept.txt", "needle\n");
    temp.write("notes.swp", "needle\n");
    let home = temp.0.join("home");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join(".gitconfig"),
        "[core]\n\texcludesFile = ~/.gitignore_global\n",
    )
    .unwrap();
    fs::write(home.join(".gitignore_global"), "*.swp\n").unwrap();

    let without_home = temp.files();
    for query in [
        grep("needle"),
        SearchQuery::Glob("*".to_owned()),
        SearchQuery::Candidates,
    ] {
        let found = run(&without_home, input(query)).await.unwrap();
        assert!(paths(&found).contains(&"notes.swp"), "{found:?}");
    }

    let mut with_home = temp.files();
    with_home.set_search_home(Some(home));
    for query in [
        grep("needle"),
        SearchQuery::Glob("*".to_owned()),
        SearchQuery::Candidates,
    ] {
        let found = run(&with_home, input(query)).await.unwrap();
        assert_eq!(paths(&found), ["kept.txt"], "{found:?}");
    }
}

#[tokio::test]
async fn an_absolute_root_inside_the_workspace_searches_what_its_relative_path_does() {
    let temp = Temp::new("absolute");
    temp.write("a.rs", "marker\n");
    temp.write("sub/b.txt", "marker\n");
    fs::create_dir_all(temp.0.join("secret")).unwrap();
    fs::write(temp.0.join("secret/key.txt"), "marker outside\n").unwrap();
    let files = temp.files();
    // The root as the host admitted it: canonical, as the model is shown it.
    let ws = fs::canonicalize(temp.ws()).unwrap();

    for (absolute, relative) in [(ws.clone(), ""), (ws.join("sub"), "sub"), (ws.join("a.rs"), "a.rs")] {
        for query in [
            grep("marker"),
            SearchQuery::Glob("**/*".to_owned()),
            SearchQuery::Candidates,
        ] {
            let mut by_relative = input(query.clone());
            by_relative.relative_path = relative.to_owned();
            let mut by_absolute = input(query);
            by_absolute.relative_path = absolute.to_str().unwrap().to_owned();
            let expected = run(&files, by_relative).await.unwrap();
            let found = run(&files, by_absolute)
                .await
                .unwrap_or_else(|error| panic!("{absolute:?} was refused: {error:?}"));
            assert!(!found.hits.is_empty(), "{absolute:?}");
            assert_eq!(paths(&found), paths(&expected), "{absolute:?}");
        }
    }

    let mut outside = input(grep("marker"));
    outside.relative_path = ws.parent().unwrap().join("secret").to_str().unwrap().to_owned();
    assert_eq!(
        run(&files, outside).await.unwrap_err(),
        WorkspaceSearchError::File(WorkspaceFileError::EscapedRoot)
    );
}

#[tokio::test]
async fn roots_and_links_that_leave_the_workspace_are_never_searched() {
    let temp = Temp::new("escape");
    temp.write("inside.txt", "marker\n");
    fs::create_dir_all(temp.0.join("secret")).unwrap();
    fs::write(temp.0.join("secret/key.txt"), "marker outside\n").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(temp.0.join("secret"), temp.ws().join("dir-link")).unwrap();
        std::os::unix::fs::symlink(temp.0.join("secret/key.txt"), temp.ws().join("file-link.txt")).unwrap();
    }
    let files = temp.files();

    for relative in ["../secret", "/etc", "dir-link", "dir-link/key.txt", "file-link.txt"] {
        for query in [
            grep("marker"),
            SearchQuery::Glob("**/*".to_owned()),
            SearchQuery::Candidates,
        ] {
            let mut request = input(query);
            request.relative_path = relative.to_owned();
            let error = run(&files, request).await.unwrap_err();
            assert!(
                matches!(
                    error,
                    WorkspaceSearchError::File(WorkspaceFileError::EscapedRoot | WorkspaceFileError::PermissionDenied)
                ),
                "{relative}: {error:?}"
            );
        }
    }

    let whole = run(&files, input(grep("marker"))).await.unwrap();
    assert_eq!(paths(&whole), ["inside.txt"]);
    let listed = run(&files, input(SearchQuery::Glob("**/*".to_owned()))).await.unwrap();
    assert!(listed.hits.iter().all(|hit| !hit.path.contains("secret")), "{listed:?}");
    let candidates = run(&files, candidate_input()).await.unwrap();
    assert!(
        candidates.hits.iter().all(|hit| !hit.path.contains("secret")),
        "{candidates:?}"
    );

    let mut unknown = input(grep("marker"));
    unknown.workspace_id = "other".to_owned();
    assert_eq!(
        run(&files, unknown).await.unwrap_err(),
        WorkspaceSearchError::File(WorkspaceFileError::PermissionDenied)
    );
}

#[tokio::test]
async fn host_caps_bound_entries_bytes_excerpts_and_paths_whatever_is_requested() {
    let temp = Temp::new("caps");
    for n in 0..10 {
        temp.write(&format!("f{n}.txt"), &format!("{}\n", "x".repeat(300)));
    }
    let limits = WorkspaceSearchLimits {
        page_entries: 3,
        page_bytes: 450,
        excerpt_bytes: 40,
        collected_matches: 6,
        ..WorkspaceSearchLimits::default()
    };
    let files = temp.files().with_search_limits(limits);

    let mut request = input(grep("xxx"));
    request.max_entries = u32::MAX;
    request.max_result_bytes = u32::MAX;
    let page = run(&files, request).await.unwrap();
    assert!(page.hits.len() <= 3);
    assert!(page.truncated && page.next.is_some());
    assert!(page.hits.iter().all(|hit| hit.excerpt.as_ref().unwrap().len() <= 40));
    let used: usize = page
        .hits
        .iter()
        .map(|hit| hit.path.len() + hit.excerpt.as_ref().unwrap().len() + HIT_OVERHEAD_BYTES)
        .sum();
    assert!(used <= 450, "{used}");

    let mut tight = input(grep("xxx"));
    tight.max_result_bytes = 10;
    assert_eq!(
        run(&files, tight).await.unwrap_err(),
        WorkspaceSearchError::File(WorkspaceFileError::LimitExceeded)
    );

    let mut long_pattern = input(grep(&"p".repeat(limits.pattern_bytes + 1)));
    long_pattern.max_entries = 1;
    assert_eq!(
        run(&files, long_pattern).await.unwrap_err(),
        WorkspaceSearchError::File(WorkspaceFileError::LimitExceeded)
    );

    let mut collected = Vec::new();
    let mut cursor = None;
    for _ in 0..10 {
        let mut request = input(grep("xxx"));
        request.cursor = cursor.take();
        let page = run(&files, request).await.unwrap();
        collected.extend(page.hits.iter().map(|hit| hit.path.clone()));
        assert!(page.truncated, "the collection ceiling hides further matches");
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(collected.len(), 6);

    let short_paths = temp.files().with_search_limits(WorkspaceSearchLimits {
        path_bytes: 3,
        ..WorkspaceSearchLimits::default()
    });
    let page = run(&short_paths, input(grep("xxx"))).await.unwrap();
    assert!(page.hits.is_empty() && page.truncated);
}

#[tokio::test]
async fn a_cursor_only_continues_the_search_that_minted_it() {
    let temp = Temp::new("cursor");
    for n in 0..4 {
        temp.write(&format!("f{n}.txt"), "hit\n");
    }
    let files = temp.files();
    let mut first = input(grep("hit"));
    first.max_entries = 2;
    let page = run(&files, first.clone()).await.unwrap();
    let cursor = page.next.expect("more remain");

    let mut next = first.clone();
    next.cursor = Some(cursor.clone());
    let second = run(&files, next).await.unwrap();
    assert_eq!(paths(&second), ["f2.txt", "f3.txt"]);
    assert!(!second.truncated && second.next.is_none());

    let invalid = |mutate: &dyn Fn(&mut SearchInput)| {
        let mut request = first.clone();
        request.cursor = Some(cursor.clone());
        mutate(&mut request);
        request
    };
    for request in [
        invalid(&|r| r.query = grep("other")),
        invalid(&|r| r.glob_filter = Some("*.rs".to_owned())),
        invalid(&|r| r.relative_path = "x".to_owned()),
        invalid(&|r| r.workspace_id = "other".to_owned()),
        invalid(&|r| {
            r.query = SearchQuery::Grep(GrepPattern {
                text: "hit".to_owned(),
                regular_expression: true,
                case_insensitive: false,
            });
        }),
        invalid(&|r| r.cursor = Some("s1.1.x.y".to_owned())),
        invalid(&|r| r.cursor = Some("junk".to_owned())),
        invalid(&|r| r.cursor = Some(String::new())),
    ] {
        let error = run(&files, request).await.unwrap_err();
        assert!(
            matches!(
                error,
                WorkspaceSearchError::InvalidCursor | WorkspaceSearchError::File(_)
            ),
            "{error:?}"
        );
    }

    temp.write("f0.txt", "changed\n");
    let mut stale = first;
    stale.cursor = Some(cursor);
    assert_eq!(
        run(&files, stale).await.unwrap_err(),
        WorkspaceSearchError::InvalidCursor,
        "a result set that moved under the cursor is refused, not silently shifted"
    );
}

#[tokio::test]
async fn output_modes_context_and_offset_shape_the_page_under_host_ceilings() {
    let temp = Temp::new("shaping");
    temp.write("a.txt", "x\nhit\ny\nhit\nz\n");
    temp.write("b.txt", "hit\n");
    let files = temp.files();

    let counts = run(&files, shaped(grep("hit"), OutputMode::Count, 0, 0))
        .await
        .expect("counted");
    assert!(counts.hits.is_empty() && counts.next.is_none());
    assert_eq!(
        counts.counts,
        Some(MatchCounts {
            matching_lines: 3,
            matching_files: 2
        })
    );

    let listed = run(&files, shaped(grep("hit"), OutputMode::FilesWithMatches, 4, 0))
        .await
        .expect("listed");
    assert_eq!(paths(&listed), ["a.txt", "b.txt"]);
    assert!(
        listed
            .hits
            .iter()
            .all(|hit| hit.line.is_none() && hit.context_before.is_empty() && hit.context_after.is_empty())
    );

    let context = run(&files, shaped(grep("hit"), OutputMode::Matches, 99, 1))
        .await
        .expect("context");
    assert_eq!(context.window, ResultWindow { start: 1, total: 3 });
    let first = &context.hits[0];
    assert_eq!(first.line, Some(4));
    assert_eq!(
        first.context_before.iter().map(|l| l.line).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(first.context_after.iter().map(|l| l.line).collect::<Vec<_>>(), [5]);

    let beyond = run(&files, shaped(grep("hit"), OutputMode::Matches, 0, 50))
        .await
        .expect("beyond");
    assert!(beyond.hits.is_empty());
    assert_eq!(beyond.window, ResultWindow { start: 3, total: 3 });
}

#[tokio::test]
async fn a_cursor_refuses_a_different_mode_context_offset_or_count() {
    let temp = Temp::new("rebind");
    for name in ["a", "b", "c"] {
        temp.write(&format!("{name}.txt"), "hit\nafter\n");
    }
    let files = temp.files();
    let mut first = shaped(grep("hit"), OutputMode::Matches, 1, 0);
    first.max_entries = 1;
    let cursor = run(&files, first.clone()).await.expect("first").next;
    assert!(cursor.is_some());

    let replay = |mode, context_lines, offset| {
        let mut input = shaped(grep("hit"), mode, context_lines, offset);
        input.max_entries = 1;
        input.cursor = cursor.clone();
        input
    };
    for rebound in [
        replay(OutputMode::FilesWithMatches, 1, 0),
        replay(OutputMode::Matches, 0, 0),
        replay(OutputMode::Matches, 2, 0),
    ] {
        assert_eq!(
            run(&files, rebound).await.unwrap_err(),
            WorkspaceSearchError::InvalidCursor
        );
    }
    assert_eq!(
        run(&files, replay(OutputMode::Matches, 1, 1)).await.unwrap_err(),
        WorkspaceSearchError::Unsupported
    );
    assert_eq!(
        run(&files, replay(OutputMode::Count, 0, 0)).await.unwrap_err(),
        WorkspaceSearchError::InvalidCursor
    );
    let next = run(&files, replay(OutputMode::Matches, 1, 0)).await.expect("same");
    assert_eq!(paths(&next), ["b.txt"]);
}

#[tokio::test]
async fn a_cancelled_search_stops_with_cancelled() {
    let temp = Temp::new("cancel");
    temp.write("a.txt", "hit\n");
    let mut files = temp.files();
    let cancel = CancelToken::new();
    files.set_search_cancellation(cancel.clone());
    cancel.cancel();
    for query in [grep("hit"), SearchQuery::Glob("*".to_owned()), SearchQuery::Candidates] {
        assert_eq!(
            run(&files, input(query)).await.unwrap_err(),
            WorkspaceSearchError::Cancelled
        );
    }
}

#[tokio::test]
async fn dropping_a_running_search_cancels_its_token() {
    let temp = Temp::new("drop");
    temp.write("a.txt", "hit\n");
    let mut files = temp.files();
    let cancel = CancelToken::new();
    files.set_search_cancellation(cancel.clone());
    let prepared = files.prepare_search(input(grep("hit"))).unwrap();
    let future = prepared.run();
    drop(future);
    assert!(!cancel.is_cancelled(), "a future that never ran has nothing to cancel");

    let prepared = files.prepare_search(input(grep("hit"))).unwrap();
    let mut future = Box::pin(prepared.run());
    assert!(futures_executor::block_on(futures_lite_poll(&mut future)).is_none());
    drop(future);
    assert!(cancel.is_cancelled());
}

async fn futures_lite_poll<F: Future + Unpin>(future: &mut F) -> Option<F::Output> {
    std::future::poll_fn(|cx| match std::pin::Pin::new(&mut *future).poll(cx) {
        Poll::Ready(value) => Poll::Ready(Some(value)),
        Poll::Pending => Poll::Ready(None),
    })
    .await
}

/// Set in the child process that runs a test under a lowered open-file limit.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const LOWERED_LIMIT_CHILD: &str = "TROGONAI_TEST_LOWERED_NOFILE_CHILD";

/// Runs the test named `test` again in a child of this test binary, so what
/// it does to the process (a lowered limit, a full search gate) cannot starve
/// tests running beside it here. Returns `true` in the child, which lowers its
/// soft limit to `soft` when given, its hard limit too when `hard_too` (so
/// nothing can raise it back), and runs the body; the parent waits for the
/// child and fails with it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "The child marker is set on this process by its parent test, so it is read from the real environment."
    )
)]
fn in_child_process(test: &str, soft: Option<u64>, hard_too: bool) -> bool {
    if std::env::var_os(LOWERED_LIMIT_CHILD).is_some() {
        if let Some(soft) = soft {
            if hard_too {
                rustix::process::setrlimit(
                    rustix::process::Resource::Nofile,
                    rustix::process::Rlimit {
                        current: Some(soft),
                        maximum: Some(soft),
                    },
                )
                .expect("lower both limits");
            } else {
                trogonai_harness_host_native::NativeFileDescriptorLimit::new()
                    .raise_to(soft)
                    .expect("lower the soft limit");
            }
        }
        return true;
    }
    let test = format!("{}::{test}", module_path!().split_once("::").expect("crate path").1);
    let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([test.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .env(LOWERED_LIMIT_CHILD, "1")
        .output()
        .expect("run the child test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn a_grep_without_context_finds_more_matching_files_than_the_descriptor_limit() {
    const MATCHING: usize = 300;
    if !in_child_process(
        "a_grep_without_context_finds_more_matching_files_than_the_descriptor_limit",
        Some(160),
        false,
    ) {
        return;
    }
    let temp = Temp::new("descriptors");
    for index in 0..MATCHING {
        temp.write(&format!("d{}/f{index}.txt", index % 10), "a hit here\n");
    }
    let files = temp.files();

    let page = run(&files, shaped(grep("hit"), OutputMode::FilesWithMatches, 0, 0))
        .await
        .expect("searched");

    assert_eq!(page.window.total as usize, MATCHING, "{page:?}");
    assert!(!page.incomplete, "{page:?}");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn a_grep_with_context_finds_more_matching_files_than_a_low_soft_limit() {
    const MATCHING: usize = 300;
    if !in_child_process(
        "a_grep_with_context_finds_more_matching_files_than_a_low_soft_limit",
        Some(160),
        false,
    ) {
        return;
    }
    let hard = trogonai_harness_host_native::NativeFileDescriptorLimit::new()
        .budget()
        .expect("read the limit")
        .maximum();
    if hard < 1024 {
        eprintln!("skipped: the hard open-files limit {hard} leaves nothing to raise the soft limit to");
        return;
    }
    let temp = Temp::new("descriptors-context");
    for index in 0..MATCHING {
        temp.write(&format!("d{}/f{index}.txt", index % 10), "before\na hit here\nafter\n");
    }
    let files = temp.files();

    let page = run(&files, shaped(grep("hit"), OutputMode::Matches, 1, 0))
        .await
        .expect("searched");

    assert_eq!(page.window.total as usize, MATCHING, "{page:?}");
    assert!(!page.incomplete, "{page:?}");
    assert!(page.hits.iter().all(|hit| hit.context_before.len() == 1), "{page:?}");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn a_grep_that_runs_out_of_open_files_fails_instead_of_answering_in_part() {
    const MATCHING: usize = 300;
    if !in_child_process(
        "a_grep_that_runs_out_of_open_files_fails_instead_of_answering_in_part",
        Some(64),
        true,
    ) {
        return;
    }
    let temp = Temp::new("descriptors-exhausted");
    for index in 0..MATCHING {
        temp.write(&format!("d{}/f{index}.txt", index % 10), "a hit here\n");
    }
    let files = temp.files();

    let outcome = run(&files, shaped(grep("hit"), OutputMode::Matches, 1, 0)).await;

    assert_eq!(
        outcome.unwrap_err(),
        WorkspaceSearchError::File(WorkspaceFileError::LimitExceeded),
        "a search that ran out of open files must not pass for a partial answer"
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn a_search_waiting_for_the_gate_stops_when_dropped_or_cancelled() {
    if !in_child_process(
        "a_search_waiting_for_the_gate_stops_when_dropped_or_cancelled",
        None,
        false,
    ) {
        return;
    }
    let temp = Temp::new("gate-wait");
    temp.write("a.txt", "hit\n");
    let mut files = temp.files();
    let full = search_gate::fill().await;

    let dropped = CancelToken::new();
    files.set_search_cancellation(dropped.clone());
    let mut future = Box::pin(files.prepare_search(input(grep("hit"))).unwrap().run());
    assert!(futures_lite_poll(&mut future).await.is_none(), "waits for the gate");
    drop(future);
    assert!(
        dropped.is_cancelled(),
        "a search dropped while waiting cancels its token"
    );

    let cancelled = CancelToken::new();
    files.set_search_cancellation(cancelled.clone());
    let waiting = tokio::spawn(files.prepare_search(input(grep("hit"))).unwrap().run());
    cancelled.cancel();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), waiting)
        .await
        .expect("a cancelled search stops waiting for the gate")
        .expect("the search task");
    assert_eq!(outcome.unwrap_err(), WorkspaceSearchError::Cancelled);
    drop(full);
}
