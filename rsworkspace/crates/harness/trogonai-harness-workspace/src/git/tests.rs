use std::sync::Mutex;
use std::time::SystemTime;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem};

use super::*;

const REGULAR_FILE_MODE: u32 = 0o100_644;
const REPO: &str = "/repo";

/// A clock where every reading is one whole budget later than the last.
///
/// The budget is checked between reads, so a clock that only moves when a
/// test tells it to can never expire one. This moves on being read, which is
/// what a slow filesystem looks like from here.
#[derive(Debug, Default)]
struct SlowClock {
    readings: Mutex<u32>,
}

impl Clock for SlowClock {
    fn now(&self) -> SystemTime {
        UNIX_EPOCH
    }

    fn elapsed(&self) -> Duration {
        let mut readings = self.readings.lock().expect("clock poisoned");
        *readings += 1;
        GIT_READ_BUDGET * *readings
    }
}

fn reader(files: MemoryFileSystem) -> GitReader {
    GitReader::new(Arc::new(files), Arc::new(FixedClock::new()))
}

fn collect(files: MemoryFileSystem) -> GitInfo {
    block_on(reader(files).collect(Path::new(REPO)))
}

fn clone_with(index: Vec<u8>) -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/repo/.git/HEAD", "ref: refs/heads/main\n")
        .with_bytes("/repo/.git/index", index)
}

fn index_entry(path: &str, size: u32, modified_seconds: u32, stage: u16) -> Vec<u8> {
    let mut entry = vec![0_u8; GIT_INDEX_ENTRY_HEADER_BYTES];
    entry[8..12].copy_from_slice(&modified_seconds.to_be_bytes());
    entry[24..28].copy_from_slice(&REGULAR_FILE_MODE.to_be_bytes());
    entry[36..40].copy_from_slice(&size.to_be_bytes());
    let length = u16::try_from(path.len()).expect("a short test path");
    entry[60..62].copy_from_slice(&((stage << 12) | length).to_be_bytes());
    entry.extend_from_slice(path.as_bytes());
    entry.push(0);
    while !entry.len().is_multiple_of(8) {
        entry.push(0);
    }
    entry
}

fn index_of(entries: &[Vec<u8>]) -> Vec<u8> {
    index_claiming(entries, u32::try_from(entries.len()).expect("a few entries"))
}

fn index_claiming(entries: &[Vec<u8>], claimed_count: u32) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend_from_slice(&2_u32.to_be_bytes());
    bytes.extend_from_slice(&claimed_count.to_be_bytes());
    for entry in entries {
        bytes.extend_from_slice(entry);
    }
    bytes
}

#[test]
fn a_head_pointing_at_a_branch_names_the_branch_without_its_prefix() {
    assert_eq!(
        HeadRef::parse("ref: refs/heads/main\n"),
        Some(HeadRef::Branch("main".to_owned()))
    );
    assert_eq!(
        HeadRef::parse("ref: refs/heads/yordis/feat-git\n"),
        Some(HeadRef::Branch("yordis/feat-git".to_owned()))
    );
}

#[test]
fn a_head_pointing_somewhere_other_than_a_branch_keeps_the_whole_ref() {
    assert_eq!(
        HeadRef::parse("ref: refs/tags/v1.0.0\n"),
        Some(HeadRef::Ref("refs/tags/v1.0.0".to_owned()))
    );
}

#[test]
fn a_detached_head_is_shortened_to_something_a_person_can_read() {
    let head = HeadRef::parse("8a61ffa670d80729a2ff1e04d5605d8effae6170\n").expect("a head");
    assert_eq!(head, HeadRef::Detached("8a61ffa670d8".to_owned()));
    assert_eq!(head.to_string(), "detached:8a61ffa670d8");
}

#[test]
fn a_detached_head_shorter_than_the_prefix_is_kept_whole() {
    assert_eq!(
        HeadRef::parse("8a61ff").map(|head| head.to_string()),
        Some("detached:8a61ff".to_owned())
    );
}

#[test]
fn a_head_that_names_nothing_is_reported_as_nothing() {
    assert_eq!(HeadRef::parse(""), None);
    assert_eq!(HeadRef::parse("  \t\r\n"), None);
}

#[test]
fn a_branch_and_a_ref_print_as_themselves() {
    assert_eq!(HeadRef::Branch("main".to_owned()).to_string(), "main");
    assert_eq!(HeadRef::Ref("refs/tags/v1".to_owned()).to_string(), "refs/tags/v1");
}

#[test]
fn the_three_remote_spellings_all_name_the_same_repository() {
    for url in [
        "https://github.com/example/project.git",
        "git@github.com:example/project.git",
        "ssh://git@github.com/example/project",
        "https://github.com/example/project",
    ] {
        let identity = GitHubRepoIdentity::from_remote_url(url).unwrap_or_else(|| panic!("{url} should parse"));
        assert_eq!(identity.owner(), "example");
        assert_eq!(identity.name(), "project");
        assert_eq!(identity.repo(), "example/project");
        assert_eq!(identity.host(), "github.com");
    }
}

#[test]
fn a_url_that_only_looks_like_github_is_refused() {
    assert_eq!(
        GitHubRepoIdentity::from_remote_url("https://github.com@evil.example/owner/repo"),
        None
    );
    assert_eq!(
        GitHubRepoIdentity::from_remote_url("https://github.com.evil.example/owner/repo"),
        None
    );
    assert_eq!(
        GitHubRepoIdentity::from_remote_url("https://gitlab.com/owner/repo"),
        None
    );
}

#[test]
fn a_remote_that_is_not_github_at_all_is_refused() {
    assert_eq!(
        GitHubRepoIdentity::from_remote_url("git@gitlab.com:owner/repo.git"),
        None
    );
    assert_eq!(GitHubRepoIdentity::from_remote_url("../relative"), None);
    assert_eq!(GitHubRepoIdentity::from_remote_url(""), None);
}

#[test]
fn a_path_that_is_not_exactly_an_owner_and_a_name_is_refused() {
    for path in [
        "",
        ".git",
        "owner",
        "owner/repo/extra",
        "owner/repo?query=1",
        "owner/repo#fragment",
        "../repo",
        "owner/..",
        "own er/repo",
        "owner/re;po",
        "/repo",
        "owner/",
    ] {
        assert_eq!(
            GitHubRepoIdentity::from_repo_path(path),
            None,
            "{path} should be refused"
        );
    }
}

#[test]
fn a_config_names_the_repository_origin_points_at() {
    let config = concat!(
        "[core]\n",
        "\trepositoryformatversion = 0\n",
        "[remote \"upstream\"]\n",
        "\turl = https://github.com/other/other.git\n",
        "[remote \"origin\"]\n",
        "\turl = git@github.com:example/project.git\n",
        "\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
    );
    let identity = GitHubRepoIdentity::from_config(config).expect("origin should be found");
    assert_eq!(identity.repo(), "example/project");
}

#[test]
fn only_the_first_url_under_origin_counts() {
    let config = concat!(
        "[remote \"origin\"]\n",
        "\turl = git@github.com:first/first.git\n",
        "\turl = git@github.com:second/second.git\n",
    );
    assert_eq!(
        GitHubRepoIdentity::from_config(config).map(|i| i.repo()),
        Some("first/first".to_owned())
    );
}

#[test]
fn comments_and_blank_lines_do_not_end_the_origin_section() {
    let config = concat!(
        "[remote \"origin\"]\n",
        "\n",
        "# a comment\n",
        "; another comment\n",
        "\turl = git@github.com:example/project.git\n",
    );
    assert_eq!(
        GitHubRepoIdentity::from_config(config).map(|i| i.repo()),
        Some("example/project".to_owned())
    );
}

#[test]
fn a_url_outside_origin_is_not_the_repository() {
    let config = concat!("[remote \"upstream\"]\n", "\turl = git@github.com:other/other.git\n",);
    assert_eq!(GitHubRepoIdentity::from_config(config), None);
    assert_eq!(GitHubRepoIdentity::from_config(""), None);
}

#[test]
fn a_section_header_that_merely_starts_with_origin_is_not_origin() {
    assert!(is_origin_remote_section("[remote \"origin\"]"));
    assert!(is_origin_remote_section("[ remote \"origin\" ]"));
    assert!(!is_origin_remote_section("[remote \"origin\" extra]"));
    assert!(!is_origin_remote_section("[remote \"origin-mirror\"]"));
    assert!(!is_origin_remote_section("[remoteorigin]"));
    assert!(!is_origin_remote_section("[core]"));
    assert!(!is_origin_remote_section("["));
}

#[test]
fn a_worktree_trogonai_could_not_read_is_not_reported_as_clean() {
    assert_eq!(WorktreeState::default(), WorktreeState::Unknown);
    assert_eq!(WorktreeState::Unknown.to_string(), "unknown");
    assert_eq!(WorktreeState::Dirty.to_string(), "dirty");
}

#[test]
fn a_repository_trogonai_knows_nothing_about_claims_nothing() {
    let info = GitInfo::default();
    assert_eq!(info.head, None);
    assert_eq!(info.remote, None);
    assert_eq!(info.worktree, WorktreeState::Unknown);
}

#[test]
fn a_directory_that_is_not_a_repository_says_nothing() {
    let files = MemoryFileSystem::new().with_file("/repo/README.md", "hello");
    assert_eq!(collect(files), GitInfo::default());
}

#[test]
fn a_root_with_no_name_is_not_looked_at() {
    let reader = reader(MemoryFileSystem::new().with_file("/repo/.git/HEAD", "ref: refs/heads/main\n"));
    assert_eq!(block_on(reader.collect(Path::new(""))), GitInfo::default());
}

#[test]
fn an_ordinary_clone_reports_its_branch_and_its_remote() {
    let files = MemoryFileSystem::new()
        .with_file("/repo/.git/HEAD", "ref: refs/heads/main\n")
        .with_file(
            "/repo/.git/config",
            "[remote \"origin\"]\n\turl = git@github.com:example/project.git\n",
        );

    let info = collect(files);
    assert_eq!(info.head, Some(HeadRef::Branch("main".to_owned())));
    assert_eq!(
        info.remote.map(|remote| remote.repo()),
        Some("example/project".to_owned())
    );
}

#[test]
fn a_dot_git_file_points_at_where_the_repository_really_is() {
    let files = MemoryFileSystem::new()
        .with_file("/repo/.git", "gitdir: /elsewhere/worktrees/one\n")
        .with_file("/elsewhere/worktrees/one/HEAD", "ref: refs/heads/feature\n");

    assert_eq!(collect(files).head, Some(HeadRef::Branch("feature".to_owned())));
}

#[test]
fn a_relative_gitdir_pointer_resolves_against_the_workspace() {
    let files = MemoryFileSystem::new()
        .with_file("/repo/.git", "gitdir: ../shared/worktrees/one\n")
        .with_file("/shared/worktrees/one/HEAD", "ref: refs/heads/feature\n");

    assert_eq!(collect(files).head, Some(HeadRef::Branch("feature".to_owned())));
}

#[test]
fn a_dot_git_pointer_that_points_nowhere_useful_is_refused() {
    for pointer in ["", "gitdir:", "gitdir:   \n", "not a pointer\n"] {
        let files = MemoryFileSystem::new()
            .with_file("/repo/.git", pointer)
            .with_file("/elsewhere/HEAD", "ref: refs/heads/main\n");
        assert_eq!(collect(files), GitInfo::default(), "{pointer:?}");
    }
}

#[test]
fn a_dot_git_symlink_is_not_followed() {
    let files = MemoryFileSystem::new()
        .with_file("/elsewhere/HEAD", "ref: refs/heads/main\n")
        .with_link("/repo/.git", "/elsewhere");

    assert_eq!(collect(files), GitInfo::default());
}

#[test]
fn a_linked_worktree_reads_its_remote_from_the_shared_directory() {
    let files = MemoryFileSystem::new()
        .with_file("/repo/.git", "gitdir: /main/.git/worktrees/one\n")
        .with_file("/main/.git/worktrees/one/HEAD", "ref: refs/heads/feature\n")
        .with_file("/main/.git/worktrees/one/commondir", "../..\n")
        .with_file(
            "/main/.git/config",
            "[remote \"origin\"]\n\turl = https://github.com/example/project.git\n",
        );

    let info = collect(files);
    assert_eq!(info.head, Some(HeadRef::Branch("feature".to_owned())));
    assert_eq!(
        info.remote.map(|remote| remote.repo()),
        Some("example/project".to_owned())
    );
}

#[test]
fn a_head_larger_than_the_budget_allows_is_refused_rather_than_truncated() {
    let files = MemoryFileSystem::new().with_file("/repo/.git/HEAD", "x".repeat(GIT_METADATA_FILE_BYTES + 1));
    assert_eq!(collect(files), GitInfo::default());
}

#[test]
fn a_config_larger_than_the_budget_allows_leaves_the_remote_unknown() {
    let mut config = "[remote \"origin\"]\n\turl = git@github.com:example/project.git\n".to_owned();
    config.push_str(&"#".repeat(GIT_CONFIG_FILE_BYTES));
    let files = MemoryFileSystem::new()
        .with_file("/repo/.git/HEAD", "ref: refs/heads/main\n")
        .with_file("/repo/.git/config", config);

    let info = collect(files);
    assert_eq!(info.head, Some(HeadRef::Branch("main".to_owned())));
    assert_eq!(info.remote, None);
}

#[test]
fn an_interrupted_operation_is_proof_the_tree_is_not_settled() {
    for marker in DIRTY_MARKERS {
        let files = MemoryFileSystem::new()
            .with_file("/repo/.git/HEAD", "ref: refs/heads/main\n")
            .with_file(format!("/repo/.git/{marker}"), "");
        assert_eq!(collect(files).worktree, WorktreeState::Dirty, "{marker}");
    }
}

#[test]
fn an_index_being_rewritten_right_now_is_not_read() {
    let files = clone_with(index_of(&[index_entry("gone.txt", 3, 0, 0)])).with_file("/repo/.git/index.lock", "");
    assert_eq!(collect(files).worktree, WorktreeState::Unknown);
}

#[test]
fn a_tracked_file_that_is_gone_is_proof_the_tree_changed() {
    let files = clone_with(index_of(&[index_entry("gone.txt", 3, 0, 0)]));
    assert_eq!(collect(files).worktree, WorktreeState::Dirty);
}

#[test]
fn a_tracked_file_whose_size_changed_is_proof_the_tree_changed() {
    let files = clone_with(index_of(&[index_entry("a.txt", 3, 7, 0)]))
        .with_file("/repo/a.txt", "grown")
        .with_modified("/repo/a.txt", UNIX_EPOCH + Duration::from_secs(7));
    assert_eq!(collect(files).worktree, WorktreeState::Dirty);
}

#[test]
fn a_tracked_file_whose_time_changed_is_proof_the_tree_changed() {
    let files = clone_with(index_of(&[index_entry("a.txt", 3, 7, 0)]))
        .with_file("/repo/a.txt", "abc")
        .with_modified("/repo/a.txt", UNIX_EPOCH + Duration::from_secs(9));
    assert_eq!(collect(files).worktree, WorktreeState::Dirty);
}

#[test]
fn a_conflicted_entry_is_proof_the_tree_changed() {
    let files = clone_with(index_of(&[index_entry("a.txt", 3, 7, 2)]))
        .with_file("/repo/a.txt", "abc")
        .with_modified("/repo/a.txt", UNIX_EPOCH + Duration::from_secs(7));
    assert_eq!(collect(files).worktree, WorktreeState::Dirty);
}

#[test]
fn every_tracked_file_matching_still_does_not_prove_the_tree_is_clean() {
    let files = clone_with(index_of(&[
        index_entry("a.txt", 3, 7, 0),
        index_entry("nested/b.txt", 1, 8, 0),
    ]))
    .with_file("/repo/a.txt", "abc")
    .with_modified("/repo/a.txt", UNIX_EPOCH + Duration::from_secs(7))
    .with_file("/repo/nested/b.txt", "z")
    .with_modified("/repo/nested/b.txt", UNIX_EPOCH + Duration::from_secs(8));

    assert_eq!(
        collect(files).worktree,
        WorktreeState::Unknown,
        "an untracked file would not appear in the index at all"
    );
}

#[test]
fn a_host_that_does_not_track_modification_times_cannot_answer() {
    let files = clone_with(index_of(&[index_entry("a.txt", 3, 7, 0)])).with_file("/repo/a.txt", "abc");
    assert_eq!(collect(files).worktree, WorktreeState::Unknown);
}

#[test]
fn a_tracked_name_that_is_now_a_directory_is_proof_the_tree_changed() {
    let files = clone_with(index_of(&[index_entry("a.txt", 3, 7, 0)])).with_file("/repo/a.txt/inside", "abc");
    assert_eq!(collect(files).worktree, WorktreeState::Dirty);
}

#[test]
fn an_entry_that_is_not_a_plain_file_is_not_compared() {
    let mut entry = index_entry("link", 3, 7, 0);
    entry[24..28].copy_from_slice(&0o120_000_u32.to_be_bytes());
    let files = clone_with(index_of(&[entry]));
    assert_eq!(collect(files).worktree, WorktreeState::Unknown);
}

#[test]
fn an_index_that_is_not_an_index_is_refused() {
    for bytes in [
        b"DIRC".to_vec(),
        b"NOPE\x00\x00\x00\x02\x00\x00\x00\x01".to_vec(),
        index_claiming(&[index_entry("a.txt", 3, 7, 0)], 0),
    ] {
        let files = clone_with(bytes);
        assert_eq!(collect(files).worktree, WorktreeState::Unknown);
    }
}

#[test]
fn an_index_in_a_version_this_reader_does_not_know_is_refused() {
    let mut bytes = index_of(&[index_entry("a.txt", 3, 7, 0)]);
    bytes[4..8].copy_from_slice(&4_u32.to_be_bytes());
    let files = clone_with(bytes);
    assert_eq!(collect(files).worktree, WorktreeState::Unknown);
}

#[test]
fn an_index_with_more_entries_than_the_budget_allows_is_refused() {
    let entries: Vec<Vec<u8>> = (0..=GIT_INDEX_ENTRIES)
        .map(|which| index_entry(&format!("f{which}.txt"), 0, 0, 0))
        .collect();
    let files = clone_with(index_of(&entries));
    assert_eq!(collect(files).worktree, WorktreeState::Unknown);
}

#[test]
fn an_index_claiming_more_entries_than_it_holds_is_refused() {
    let files = clone_with(index_claiming(&[index_entry("a.txt", 3, 7, 0)], 3))
        .with_file("/repo/a.txt", "abc")
        .with_modified("/repo/a.txt", UNIX_EPOCH + Duration::from_secs(7));
    assert_eq!(collect(files).worktree, WorktreeState::Unknown);
}

#[test]
fn an_index_larger_than_the_budget_allows_is_refused() {
    let mut bytes = index_of(&[index_entry("a.txt", 3, 7, 0)]);
    bytes.resize(usize::try_from(GIT_INDEX_FILE_BYTES).expect("a small cap") + 1, 0);
    let files = clone_with(bytes);
    assert_eq!(collect(files).worktree, WorktreeState::Unknown);
}

#[test]
fn an_index_entry_naming_a_path_outside_the_workspace_is_refused() {
    for path in ["/etc/passwd", "../outside", "a//b", "./a", "a/../b"] {
        let files = clone_with(index_of(&[index_entry(path, 3, 7, 0)]));
        assert_eq!(collect(files).worktree, WorktreeState::Unknown, "{path}");
    }
}

#[test]
fn a_path_running_past_the_end_of_the_index_is_refused() {
    let mut entry = index_entry("a.txt", 3, 7, 0);
    entry[60..62].copy_from_slice(&200_u16.to_be_bytes());
    let files = clone_with(index_of(&[entry]));
    assert_eq!(collect(files).worktree, WorktreeState::Unknown);
}

#[test]
fn a_long_path_the_index_never_terminated_is_refused() {
    let mut entry = index_entry("a.txt", 3, 7, 0);
    entry[60..62].copy_from_slice(&0x0fff_u16.to_be_bytes());
    entry.truncate(GIT_INDEX_ENTRY_HEADER_BYTES);
    entry.extend_from_slice(b"unterminated");
    let files = clone_with(index_of(&[entry]));
    assert_eq!(collect(files).worktree, WorktreeState::Unknown);
}

#[test]
fn a_long_path_the_index_did_terminate_is_read_to_its_end() {
    let long_name = "n".repeat(0x0fff);
    let mut entry = index_entry(&long_name, 3, 7, 0);
    entry[60..62].copy_from_slice(&0x0fff_u16.to_be_bytes());
    let files = clone_with(index_of(&[entry]));
    assert_eq!(
        collect(files).worktree,
        WorktreeState::Dirty,
        "the name is read past the flags cap and then found missing"
    );
}

#[test]
fn a_read_that_runs_out_of_budget_gives_up_rather_than_carrying_on() {
    let files = MemoryFileSystem::new()
        .with_file("/repo/.git/HEAD", "ref: refs/heads/main\n")
        .with_file(
            "/repo/.git/config",
            "[remote \"origin\"]\n\turl = git@github.com:example/project.git\n",
        );
    assert_eq!(
        collect(files.clone()).head,
        Some(HeadRef::Branch("main".to_owned())),
        "the same repository answers when the reads are fast"
    );

    let slow = GitReader::new(Arc::new(files), Arc::new(SlowClock::default()));
    assert_eq!(block_on(slow.collect(Path::new(REPO))), GitInfo::default());
}

#[test]
fn an_entry_length_rounds_up_to_the_boundary_git_pads_to() {
    assert_eq!(align_index_entry_len(0), 0);
    assert_eq!(align_index_entry_len(1), 8);
    assert_eq!(align_index_entry_len(8), 8);
    assert_eq!(align_index_entry_len(63), 64);
    assert_eq!(align_index_entry_len(64), 64);
}

#[test]
fn an_index_path_is_only_safe_when_it_stays_inside() {
    assert!(is_safe_index_path("a.txt"));
    assert!(is_safe_index_path("nested/deeper/a.txt"));
    assert!(!is_safe_index_path(""));
    assert!(!is_safe_index_path("/absolute"));
    assert!(!is_safe_index_path(".."));
    assert!(!is_safe_index_path("a/../b"));
    assert!(!is_safe_index_path("a/./b"));
    assert!(!is_safe_index_path("a//b"));
}
