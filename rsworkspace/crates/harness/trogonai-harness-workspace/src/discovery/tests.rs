use futures_executor::block_on;
use trogonai_harness_host::env::HomeDirectory;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::repository::fixture::{HashFormat, TestEntry, build_index, with_git_dir};

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").expect("a static absolute root")
}

fn discovery(files: MemoryFileSystem) -> FileDiscovery {
    FileDiscovery::new(Arc::new(files))
}

fn named(found: &Discovered) -> Vec<&str> {
    found.paths.iter().map(RelativePath::as_str).collect()
}

fn repository(tracked: &[&str]) -> MemoryFileSystem {
    let entries: Vec<TestEntry> = tracked.iter().map(|path| TestEntry::file(path)).collect();
    with_git_dir(MemoryFileSystem::new(), "/w/.git")
        .with_bytes("/w/.git/index", build_index(2, HashFormat::Sha1, &entries, b""))
}

fn files_of(discovery: &FileDiscovery, options: &DiscoveryOptions) -> Discovered {
    block_on(discovery.files(&root(), options, &CancelToken::new())).expect("the scan succeeded")
}

fn directories_of(discovery: &FileDiscovery, options: &DiscoveryOptions) -> Discovered {
    block_on(discovery.directories(&root(), options, &CancelToken::new())).expect("the scan succeeded")
}

#[test]
fn a_repository_is_listed_the_way_git_lists_it() {
    let files = repository(&[".gitignore", "README.md", "src/main.rs", "dist/keep.js"])
        .with_file("/w/.gitignore", "dist/\n*.log\n")
        .with_file("/w/README.md", "readme\n")
        .with_file("/w/src/main.rs", "main\n")
        .with_file("/w/dist/keep.js", "kept\n")
        .with_file("/w/dist/bundle.js", "built\n")
        .with_file("/w/debug.log", "noise\n")
        .with_file("/w/new.txt", "new\n")
        .with_file("/w/.hidden/inside.txt", "hidden\n");
    let discovery = discovery(files);

    let tracked = files_of(&discovery, &DiscoveryOptions::new());
    assert_eq!(tracked.source, Source::Repository);
    assert_eq!(
        named(&tracked),
        [".gitignore", "README.md", "dist/keep.js", "src/main.rs"],
        "a tracked file stays listed even when a pattern matches it"
    );

    let all = DiscoveryOptions::new().with_tracked(TrackedFiles::TrackedAndUntracked);
    assert_eq!(
        named(&files_of(&discovery, &all)),
        [".gitignore", "README.md", "dist/keep.js", "new.txt", "src/main.rs"]
    );
    assert_eq!(
        named(&files_of(&discovery, &all.clone().including_hidden_in_repository())),
        [
            ".gitignore",
            ".hidden/inside.txt",
            "README.md",
            "dist/keep.js",
            "new.txt",
            "src/main.rs"
        ]
    );

    let untracked = DiscoveryOptions::new().with_tracked(TrackedFiles::UntrackedOnly);
    assert_eq!(named(&files_of(&discovery, &untracked)), ["new.txt"]);
}

#[test]
fn nested_ignore_files_info_exclude_and_the_users_excludes_file_all_apply() {
    let files = with_git_dir(MemoryFileSystem::new(), "/w/.git")
        .with_file("/w/.git/info/exclude", "secret.txt\n")
        .with_file("/w/src/.gitignore", "generated/\n")
        .with_file("/w/src/a.rs", "a\n")
        .with_file("/w/src/generated/b.rs", "b\n")
        .with_file("/w/secret.txt", "secret\n")
        .with_file("/w/notes.swp", "swap\n")
        .with_file("/w/top.txt", "top\n")
        .with_file("/home/u/.gitconfig", "[core]\n\texcludesFile = ~/.gitignore_global\n")
        .with_file("/home/u/.gitignore_global", "*.swp\n");
    let options = DiscoveryOptions::new().with_tracked(TrackedFiles::TrackedAndUntracked);
    let home = HomeDirectory::new("/home/u").expect("an absolute home");

    let with_user = discovery(files.clone()).with_git_user_config(GitUserConfig::at_home(home));
    assert_eq!(
        named(&files_of(&with_user, &options)),
        ["src/.gitignore", "src/a.rs", "top.txt"]
    );

    let without_user = discovery(files);
    assert_eq!(
        named(&files_of(&without_user, &options)),
        ["notes.swp", "src/.gitignore", "src/a.rs", "top.txt"]
    );
}

#[test]
fn submodules_and_nested_repositories_are_folders_that_are_never_entered() {
    let index = build_index(
        2,
        HashFormat::Sha1,
        &[TestEntry::file("main.rs"), TestEntry::gitlink("vendor/lib")],
        b"",
    );
    let files = with_git_dir(MemoryFileSystem::new(), "/w/.git")
        .with_bytes("/w/.git/index", index)
        .with_file("/w/main.rs", "main\n")
        .with_file("/w/vendor/lib/.git", "gitdir: ../../.git/modules/lib\n")
        .with_file("/w/vendor/lib/inner.rs", "inner\n");
    let files = with_git_dir(files, "/w/other/.git").with_file("/w/other/x.rs", "x\n");
    let discovery = discovery(files);
    let options = DiscoveryOptions::new().with_tracked(TrackedFiles::TrackedAndUntracked);

    assert_eq!(named(&files_of(&discovery, &options)), ["main.rs"]);
    assert_eq!(
        named(&directories_of(&discovery, &options)),
        ["other", "vendor", "vendor/lib"]
    );
}

#[test]
fn a_directory_listing_keeps_empty_and_tracked_folders_and_drops_ignored_ones() {
    let files = repository(&[".gitignore", "build/out.txt"])
        .with_file("/w/.gitignore", "build/\nignored-dir/\n")
        .with_file("/w/build/out.txt", "out\n")
        .with_directory("/w/empty-dir")
        .with_directory("/w/nested-empty/deep")
        .with_directory("/w/ignored-dir/deep");

    assert_eq!(
        named(&directories_of(&discovery(files), &DiscoveryOptions::new())),
        ["build", "empty-dir", "nested-empty", "nested-empty/deep"]
    );
}

#[test]
fn an_unusable_index_still_applies_the_ignore_rules() {
    let files = with_git_dir(MemoryFileSystem::new(), "/w/.git")
        .with_file("/w/.git/index", "DIRC garbage")
        .with_file("/w/.gitignore", "*.log\n")
        .with_file("/w/kept.txt", "kept\n")
        .with_file("/w/noise.log", "noise\n");
    let discovery = discovery(files);

    let all = DiscoveryOptions::new().with_tracked(TrackedFiles::TrackedAndUntracked);
    assert_eq!(named(&files_of(&discovery, &all)), [".gitignore", "kept.txt"]);
    assert!(named(&files_of(&discovery, &DiscoveryOptions::new())).is_empty());
}

#[test]
fn outside_a_repository_ignore_files_and_generated_names_apply() {
    let files = MemoryFileSystem::new()
        .with_file("/w/.gitignore", "*.tmp\n")
        .with_file("/w/keep.rs", "keep\n")
        .with_file("/w/scratch.tmp", "scratch\n")
        .with_file("/w/node_modules/pkg/index.js", "dep\n")
        .with_file("/w/.hidden/inside.txt", "hidden\n");

    let found = files_of(&discovery(files), &DiscoveryOptions::new());
    assert_eq!(found.source, Source::Recursive);
    assert_eq!(named(&found), [".gitignore", "keep.rs"]);
}

#[test]
fn the_cap_counts_files_and_not_the_folders_above_them() {
    let files = MemoryFileSystem::new()
        .with_file("/w/a/one.txt", "1\n")
        .with_file("/w/a/two.txt", "2\n")
        .with_file("/w/b/three.txt", "3\n");
    let discovery = discovery(files);

    let capped = files_of(&discovery, &DiscoveryOptions::new().with_candidate_cap(2));
    assert_eq!(named(&capped), ["a/one.txt", "a/two.txt"]);
    assert_eq!(capped.cap_reason(), Some(CapReason::CandidateCap));

    let whole = files_of(&discovery, &DiscoveryOptions::new().with_candidate_cap(3));
    assert_eq!(whole.paths.len(), 3);
    assert!(!whole.incomplete());
}

#[test]
fn a_tree_of_folders_past_the_collect_limit_stops_the_scan() {
    let files = (0..10).fold(MemoryFileSystem::new(), |files, index| {
        files.with_directory(format!("/w/d{index}/inner"))
    });

    let found = directories_of(&discovery(files), &DiscoveryOptions::new().with_candidate_cap(1));
    assert_eq!(found.paths.len(), 1);
    assert!(found.incomplete());
}

#[test]
fn a_cancelled_scan_stops() {
    let cancel = CancelToken::new();
    cancel.cancel();

    let error = block_on(discovery(MemoryFileSystem::new()).files(&root(), &DiscoveryOptions::new(), &cancel))
        .expect_err("a cancelled listing does not answer");
    assert!(matches!(error, DiscoveryError::Cancelled));
}

#[test]
fn a_walk_finds_nested_files_and_skips_generated_directories() {
    let files = MemoryFileSystem::new()
        .with_file("/w/src/main.zig", "main\n")
        .with_file("/w/src/nested/lib.zig", "lib\n")
        .with_file("/w/node_modules/pkg/ignored.zig", "ignored\n")
        .with_file("/w/.zig-cache/o/ignored.o", "ignored\n");

    let found = block_on(discovery(files).files(
        &root(),
        &DiscoveryOptions::new().without_ignore_rules(),
        &CancelToken::new(),
    ))
    .expect("the walk succeeded");

    assert_eq!(found.source, Source::Recursive);
    assert_eq!(named(&found), ["src/main.zig", "src/nested/lib.zig"]);
}

#[test]
fn a_walk_offers_a_linked_directory_without_walking_into_it() {
    let files = MemoryFileSystem::new()
        .with_file("/w/real/inside.txt", "inside\n")
        .with_link("/w/linked", "/w/real");

    let found = block_on(discovery(files).files(
        &root(),
        &DiscoveryOptions::new().without_ignore_rules(),
        &CancelToken::new(),
    ))
    .expect("the walk succeeded");

    assert!(named(&found).contains(&"linked"));
    assert!(
        !named(&found).contains(&"linked/inside.txt"),
        "following a link is how a walk leaves the workspace and how it loops"
    );
}

#[test]
fn a_walk_for_directories_keeps_the_empty_ones() {
    let files = MemoryFileSystem::new()
        .with_directory("/w/empty/deep")
        .with_directory("/w/.hidden/empty")
        .with_directory("/w/ignored-dir/deep");

    let found = block_on(
        discovery(files).directories(
            &root(),
            &DiscoveryOptions::new()
                .without_ignore_rules()
                .including_hidden()
                .with_ignored(["ignored-dir"])
                .sorted(),
            &CancelToken::new(),
        ),
    )
    .expect("the walk succeeded");

    assert_eq!(
        named(&found),
        [".hidden", ".hidden/empty", "empty", "empty/deep"],
        "an empty directory is a directory a file can be put in"
    );
}

#[test]
fn a_hidden_directory_is_walked_only_when_it_was_asked_for() {
    let files = MemoryFileSystem::new().with_file("/w/.hidden/inside.txt", "x\n");

    let hidden = block_on(discovery(files.clone()).files(
        &root(),
        &DiscoveryOptions::new().without_ignore_rules(),
        &CancelToken::new(),
    ))
    .expect("the walk succeeded");
    assert!(named(&hidden).is_empty());

    let shown = block_on(discovery(files).files(
        &root(),
        &DiscoveryOptions::new().without_ignore_rules().including_hidden(),
        &CancelToken::new(),
    ))
    .expect("the walk succeeded");
    assert_eq!(named(&shown), [".hidden/inside.txt"]);
}

#[test]
fn a_walk_stops_at_the_cap_and_says_that_it_did() {
    let files = MemoryFileSystem::new()
        .with_directory("/w/first")
        .with_directory("/w/second");

    let found = block_on(discovery(files).directories(
        &root(),
        &DiscoveryOptions::new().without_ignore_rules().with_candidate_cap(1),
        &CancelToken::new(),
    ))
    .expect("the walk succeeded");

    assert_eq!(found.paths.len(), 1);
    assert!(found.incomplete());
    assert_eq!(found.cap_reason(), Some(CapReason::CandidateCap));
}

#[test]
fn a_cancelled_walk_stops_before_it_asks_the_host_anything() {
    let cancel = CancelToken::new();
    cancel.cancel();

    let error = block_on(discovery(MemoryFileSystem::new()).files(
        &root(),
        &DiscoveryOptions::new().without_ignore_rules(),
        &cancel,
    ))
    .expect_err("a cancelled listing does not answer");

    assert!(matches!(error, DiscoveryError::Cancelled));
}

#[test]
fn a_root_the_host_cannot_open_is_a_typed_failure() {
    let error = block_on(discovery(MemoryFileSystem::new()).files(
        &root(),
        &DiscoveryOptions::new().without_ignore_rules(),
        &CancelToken::new(),
    ))
    .expect_err("an unreadable root cannot prove an empty workspace");
    assert!(matches!(
        error,
        DiscoveryError::Fs(trogonai_harness_host::FsError::NotFound(_))
    ));
}

#[test]
fn a_dot_directory_is_hidden_and_the_directory_itself_is_not() {
    assert!(is_hidden_name(".hidden"));
    assert!(!is_hidden_name("."));
    assert!(!is_hidden_name("visible"));

    assert!(path_contains_hidden_directory_component(".hidden/file.txt"));
    assert!(path_contains_hidden_directory_component("src/.hidden/x"));
    assert!(
        !path_contains_hidden_directory_component("src/.dotfile"),
        "a tracked dotfile is a file the project has"
    );
    assert!(!path_contains_hidden_directory_component(".dotfile"));
}
