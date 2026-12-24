use futures_executor::block_on;
use trogonai_harness_host::env::HomeDirectory;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::index::HashFormat;
use super::index::build::{TestEntry, build_index};
use super::layout::fixture::with_git_dir;
use super::*;

async fn rules_for(files: &dyn FileSystem, user: &GitUserConfig, root: &Path) -> Rules {
    let mut budget = DiscoveryBudget::new(crate::discovery_budget::DiscoveryLimits::default());
    let mut coverage = DiscoveryCoverage::default();
    super::rules_for(files, user, root, &mut budget, &mut coverage, &CancelToken::new())
        .await
        .unwrap()
}

async fn directory_list(files: &dyn FileSystem, directory: &Path, rule_dir: &str) -> Option<Arc<PatternList>> {
    let mut budget = DiscoveryBudget::new(crate::discovery_budget::DiscoveryLimits::default());
    let mut coverage = DiscoveryCoverage::default();
    super::directory_list(
        files,
        directory,
        rule_dir,
        &mut budget,
        &mut coverage,
        &CancelToken::new(),
    )
    .await
    .unwrap()
}

fn decide_in(rules: &Rules, path: &str) -> Decision {
    decide(rules.lists.iter().map(AsRef::as_ref), path, false, rules.case_folding)
}

#[test]
fn repository_wide_sources_load_in_gits_precedence() {
    let files = with_git_dir(MemoryFileSystem::new(), "/t/repo/.git")
        .with_file("/t/repo/.git/info/exclude", "!keep.tmp\n")
        .with_file("/t/home/.gitconfig", "[core]\nexcludesfile = ~/global-ignore\n")
        .with_file("/t/home/global-ignore", "*.tmp\n");
    let user = GitUserConfig::at_home(HomeDirectory::new("/t/home").expect("absolute"));

    let rules = block_on(rules_for(&files, &user, Path::new("/t/repo")));
    assert!(rules.repository());
    assert_eq!(rules.lists.len(), 2);
    assert_eq!(decide_in(&rules, "a.tmp"), Decision::Excluded);
    assert_eq!(decide_in(&rules, "keep.tmp"), Decision::Included);

    let without_user = block_on(rules_for(&files, &GitUserConfig::none(), Path::new("/t/repo")));
    assert_eq!(decide_in(&without_user, "a.tmp"), Decision::None);
}

#[test]
fn a_directory_gitignore_loads_with_its_base_and_refuses_links() {
    let files = MemoryFileSystem::new()
        .with_file("/t/sub/.gitignore", "/local\n")
        .with_file("/t/target", "x\n")
        .with_link("/t/linked/.gitignore", "/t/target");

    let list = block_on(directory_list(&files, Path::new("/t/sub"), "sub")).expect("a list");
    let fold = CaseFolding::default();
    assert_eq!(decide([list.as_ref()], "sub/local", false, fold), Decision::Excluded);
    assert_eq!(decide([list.as_ref()], "local", false, fold), Decision::None);
    assert!(block_on(directory_list(&files, Path::new("/t"), "")).is_none());
    assert!(block_on(directory_list(&files, Path::new("/t/linked"), "linked")).is_none());
}

#[test]
fn the_index_names_tracked_files_their_folders_and_gitlinks() {
    let index = build_index(
        2,
        HashFormat::Sha1,
        &[
            TestEntry::file("a/b/c.txt"),
            TestEntry::file("top.txt"),
            TestEntry::gitlink("mod"),
        ],
        b"",
    );
    let files = with_git_dir(MemoryFileSystem::new(), "/t/repo/.git")
        .with_bytes("/t/repo/.git/index", index)
        .with_directory("/t/repo/a/b");

    let rules = block_on(rules_for(&files, &GitUserConfig::none(), Path::new("/t/repo/a")));
    let tracked = rules.tracked.expect("a repository");
    assert_eq!(rules.prefix, "a");
    assert!(tracked.files.contains("a/b/c.txt"));
    assert!(tracked.files.contains("top.txt"));
    assert!(tracked.gitlinks.contains("mod"));
    assert!(!tracked.files.contains("mod"));
    assert!(tracked.directories.contains("a"));
    assert!(tracked.directories.contains("a/b"));
}

#[test]
fn an_ignored_root_and_a_malformed_index_fall_back_safely() {
    let files = with_git_dir(MemoryFileSystem::new(), "/t/repo/.git")
        .with_file("/t/repo/.gitignore", "dist/\n")
        .with_file("/t/repo/.git/index", "DIRC garbage")
        .with_directory("/t/repo/dist/sub")
        .with_directory("/t/repo/src");

    let ignored = block_on(rules_for(&files, &GitUserConfig::none(), Path::new("/t/repo/dist/sub")));
    assert!(!ignored.repository());

    let malformed = block_on(rules_for(&files, &GitUserConfig::none(), Path::new("/t/repo/src")));
    let tracked = malformed.tracked.expect("still a repository");
    assert!(tracked.files.is_empty());
}
