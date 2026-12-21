use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::file_index_cache::save_to;

fn root(path: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(path).expect("an absolute root")
}

fn discovery(files: MemoryFileSystem) -> FileDiscovery {
    FileDiscovery::new(Arc::new(files))
}

fn load(files: MemoryFileSystem, scope: &AccessScope) -> LoadOutcome {
    block_on(load_index(&discovery(files), scope, &CancelToken::new(), None)).outcome
}

fn offered(files: MemoryFileSystem, scope: &AccessScope) -> Vec<(String, CandidateKind)> {
    block_on(discover_scope_candidates(&discovery(files), scope, &CancelToken::new()))
        .expect("the scope could be read")
        .into_iter()
        .map(|entry| (entry.path().to_owned(), entry.kind()))
        .collect()
}

fn named(offered: &[(String, CandidateKind)]) -> Vec<&str> {
    offered.iter().map(|(path, _)| path.as_str()).collect()
}

#[test]
fn a_root_offers_its_files_and_the_directories_holding_them_as_one_sorted_list() {
    let files = MemoryFileSystem::new()
        .with_file("/w/src/main.rs", "main\n")
        .with_file("/w/README.md", "readme\n");

    let scope = AccessScope::primary_only(root("/w"));
    let found = offered(files, &scope);

    assert_eq!(named(&found), ["README.md", "src", "src/main.rs"]);
    assert_eq!(found[1].1, CandidateKind::Directory);
    assert_eq!(found[2].1, CandidateKind::File);
}

#[test]
fn a_path_from_a_second_root_is_offered_absolute() {
    let files = MemoryFileSystem::new()
        .with_file("/w/here.txt", "here\n")
        .with_file("/other/there.txt", "there\n");

    let scope = AccessScope::new(root("/w"), [root("/other")]);
    let found = offered(files, &scope);

    assert!(named(&found).contains(&"here.txt"));
    assert!(
        named(&found).contains(&"/other/there.txt"),
        "a bare `there.txt` would name a file under the primary root instead"
    );
}

#[test]
fn the_git_directory_is_never_offered() {
    let files = MemoryFileSystem::new()
        .with_file("/w/kept.txt", "kept\n")
        .with_file("/w/.git/config", "[core]\n")
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_directory("/w/.git/objects")
        .with_directory("/w/.git/refs")
        .with_file("/w/nested/.git/HEAD", "ref: refs/heads/main\n")
        .with_directory("/w/nested/.git/objects")
        .with_directory("/w/nested/.git/refs");

    let scope = AccessScope::primary_only(root("/w"));
    let found = offered(files, &scope);

    assert!(
        !named(&found).iter().any(|path| path.contains(".git")),
        "offered {:?}",
        named(&found)
    );
    assert!(named(&found).contains(&"kept.txt"));
}

#[test]
fn a_link_is_offered_as_the_file_it_is_named_as() {
    let files = MemoryFileSystem::new()
        .with_file("/w/real/inside.txt", "inside\n")
        .with_link("/w/linked", "/w/real");

    let scope = AccessScope::primary_only(root("/w"));
    let found = offered(files, &scope);

    assert!(
        found.contains(&("linked".to_owned(), CandidateKind::File)),
        "offered {found:?}"
    );
}

#[test]
fn a_root_nobody_can_read_costs_only_itself() {
    let files = MemoryFileSystem::new().with_file("/w/kept.txt", "kept\n");

    let scope = AccessScope::new(root("/w"), [root("/gone")]);
    let found = offered(files, &scope);

    assert!(named(&found).contains(&"kept.txt"));
}

#[test]
fn a_scope_whose_every_root_refuses_is_a_failed_load() {
    let files = MemoryFileSystem::new().with_file("/elsewhere/kept.txt", "kept\n");

    let scope = AccessScope::primary_only(root("/gone"));
    let outcome = load(files, &scope);

    let LoadOutcome::Failed(failure) = outcome else {
        panic!("a scope with nothing readable in it is not an empty index")
    };
    assert_eq!(failure.stage, LoadStage::Discovery);
    assert_eq!(IndexState::Failed, LoadOutcome::Failed(failure).state());
}

#[test]
fn a_load_the_caller_stopped_is_not_a_failed_one() {
    let files = MemoryFileSystem::new().with_file("/w/kept.txt", "kept\n");
    let cancel = CancelToken::new();
    cancel.cancel();

    let scope = AccessScope::primary_only(root("/w"));
    let outcome = block_on(load_index(&discovery(files), &scope, &cancel, None)).outcome;

    assert!(matches!(outcome, LoadOutcome::Cancelled));
}

#[test]
fn the_index_a_load_produces_answers_a_query() {
    let files = MemoryFileSystem::new()
        .with_file("/w/src/main.rs", "main\n")
        .with_file("/w/docs/guide.md", "guide\n");

    let scope = AccessScope::primary_only(root("/w"));
    let outcome = load(files, &scope);

    let index = outcome.index().expect("the scope could be read");
    let results = index.search("main", 8);
    assert_eq!(results.first().map(|result| result.path), Some("src/main.rs"));
}

#[test]
fn a_name_the_index_offered_is_asked_about_again_before_it_is_used() {
    let files = MemoryFileSystem::new()
        .with_file("/w/kept.txt", "kept\n")
        .with_directory("/w/folder");
    let scope = AccessScope::primary_only(root("/w"));

    assert!(block_on(current_candidate_kind(
        &files,
        &scope,
        "kept.txt",
        CandidateKind::File
    )));
    assert!(block_on(current_candidate_kind(
        &files,
        &scope,
        "folder",
        CandidateKind::Directory
    )));
    assert!(
        !block_on(current_candidate_kind(&files, &scope, "folder", CandidateKind::File)),
        "a directory is not the file the picker was told it had"
    );
    assert!(
        !block_on(current_candidate_kind(&files, &scope, "gone.txt", CandidateKind::File)),
        "a listing is a moment old and the file may not be there any more"
    );
}

#[test]
fn a_name_outside_every_root_is_refused_however_real_it_is() {
    let files = MemoryFileSystem::new().with_file("/elsewhere/real.txt", "real\n");
    let scope = AccessScope::primary_only(root("/w"));

    assert!(!block_on(current_candidate_kind(
        &files,
        &scope,
        "/elsewhere/real.txt",
        CandidateKind::File
    )));
    assert!(!block_on(current_candidate_kind(
        &files,
        &scope,
        "../elsewhere/real.txt",
        CandidateKind::File
    )));
}

struct FixedClock;

impl trogonai_harness_host::clock::Clock for FixedClock {
    fn now(&self) -> std::time::SystemTime {
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_700_000_000_000)
    }

    fn elapsed(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

#[test]
fn a_warm_cache_paints_before_the_workspace_is_scanned() {
    block_on(async {
        let home = "/home/tester";
        let memory = MemoryFileSystem::new()
            .with_directory("/w")
            .with_file("/w/new.zig", "new\n");
        let host_files: Arc<dyn FileSystem> = Arc::new(memory.clone());
        let scope = AccessScope::primary_only(root("/w"));
        let environment = MapEnvironment::new().with("HOME", home);
        save_to(
            host_files.as_ref(),
            home,
            &FixedClock,
            &scope,
            &[IndexedPath::new("stale.zig".to_owned(), CandidateKind::File)],
        )
        .await
        .expect("seeded");

        let mut attempt = IndexCacheAttempt::default();
        let discovery = FileDiscovery::new(Arc::clone(&host_files));
        let first = load_index(
            &discovery,
            &scope,
            &CancelToken::new(),
            Some(IndexLoadCache {
                files: host_files.as_ref(),
                environment: &environment,
                clock: &FixedClock,
                attempt: &mut attempt,
            }),
        )
        .await;
        assert!(first.from_cache);
        assert_eq!(
            first
                .outcome
                .index()
                .and_then(|index| index.search("stale", 4).first().map(|hit| hit.path)),
            Some("stale.zig")
        );

        let second = load_index(
            &discovery,
            &scope,
            &CancelToken::new(),
            Some(IndexLoadCache {
                files: host_files.as_ref(),
                environment: &environment,
                clock: &FixedClock,
                attempt: &mut attempt,
            }),
        )
        .await;
        assert!(!second.from_cache);
        assert_eq!(
            second
                .outcome
                .index()
                .and_then(|index| index.search("new", 4).first().map(|hit| hit.path)),
            Some("new.zig")
        );
    });
}

#[test]
fn a_symlink_counts_as_a_file_and_a_directory_never_does() {
    assert!(candidate_kind_matches(CandidateKind::File, FileKind::File));
    assert!(candidate_kind_matches(CandidateKind::File, FileKind::SymLink));
    assert!(!candidate_kind_matches(CandidateKind::File, FileKind::Directory));
    assert!(candidate_kind_matches(CandidateKind::Directory, FileKind::Directory));
    assert!(!candidate_kind_matches(CandidateKind::Directory, FileKind::SymLink));
    assert!(!candidate_kind_matches(CandidateKind::File, FileKind::Other));
}
