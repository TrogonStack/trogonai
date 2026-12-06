use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

fn root(path: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(path).expect("an absolute root")
}

#[test]
fn interactive_workspace_runtime_owns_scope_and_index_lifecycle() {
    block_on(async {
        let files = Arc::new(
            MemoryFileSystem::new()
                .with_directory("/primary")
                .with_directory("/shared")
                .with_file("/shared/note.txt", ""),
        );
        let host_files: Arc<dyn FileSystem> = files.clone();
        let access = WorkspaceAccess::load(
            &DirectoryIdentities::new(Arc::clone(&host_files)),
            &root("/primary"),
            &[],
            &[PathBuf::from("/shared")],
            false,
        )
        .await
        .expect("launch access");
        let mut runtime = WorkspaceRuntime::new(root("/primary"), access, host_files, true);

        assert_eq!(runtime.scope().additional(), &[root("/shared")]);
        runtime.start_file_index().await;
        assert_eq!(runtime.index_state(), IndexState::Ready);
        assert_eq!(
            runtime.file_completions("note", 8).await.expect("search")[0].path,
            "/shared/note.txt"
        );

        files
            .remove(root("/shared").join("note.txt").as_path())
            .await
            .expect("remove file");
        files.remove_dir(root("/shared").as_path()).await.expect("remove");
        assert!(runtime.refresh_availability().await.expect("refresh"));
        assert!(runtime.scope().additional().is_empty());

        files.create_dir_all(root("/shared").as_path()).await.expect("create");
        assert!(runtime.refresh_availability().await.expect("refresh"));
        assert_eq!(runtime.scope().additional(), &[root("/shared")]);

        let replacement = runtime.access().cleared();
        assert!(runtime.install(replacement).await);
        assert!(runtime.scope().additional().is_empty());
    });
}

#[test]
fn completion_queries_route_by_their_shape() {
    block_on(async {
        let files: Arc<dyn FileSystem> = Arc::new(
            MemoryFileSystem::new()
                .with_directory("/w")
                .with_directory("/w/src")
                .with_file("/w/src/main.rs", ""),
        );
        let mut runtime = WorkspaceRuntime::new(root("/w"), WorkspaceAccess::empty(false), files, true);
        runtime.start_file_index().await;

        assert!(WorkspaceRuntime::file_completions_depend_on_index("main"));
        assert!(!WorkspaceRuntime::file_completions_depend_on_index("src/ma"));
        assert_eq!(
            runtime.file_completions("main", 8).await.expect("index")[0].path,
            "src/main.rs"
        );
        assert_eq!(
            runtime.file_completions("src/ma", 8).await.expect("directory")[0].path,
            "src/main.rs"
        );
        assert!(
            runtime
                .is_current_file_completion("main", "src/main.rs", CandidateKind::File)
                .await
        );
    });
}

fn indexed_workspace() -> SharedWorkspace {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new().with_directory("/w").with_file("/w/main.rs", ""));
    SharedWorkspace::new(WorkspaceRuntime::new(
        root("/w"),
        WorkspaceAccess::empty(false),
        files,
        true,
    ))
}

#[test]
fn a_search_during_an_index_build_returns_without_waiting_for_it() {
    let workspace = indexed_workspace();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let (done_tx, done) = std::sync::mpsc::channel::<()>();

    workspace.start_index_with(
        Box::new(move |job| {
            gate.recv().expect("the test releases the build");
            block_on(job.run())
        }),
        move || {
            let _ = done_tx.send(());
        },
    );

    assert_eq!(workspace.lock().index_state(), IndexState::Loading);
    let during = block_on(workspace.file_completions("main", 8)).expect("a search");
    assert!(during.is_empty(), "nothing is indexed while it builds");
    assert_eq!(workspace.lock().index_state(), IndexState::Loading);

    release.send(()).expect("the build is waiting");
    done.recv_timeout(std::time::Duration::from_secs(10))
        .expect("the build finishes once released");
    assert_eq!(workspace.lock().index_state(), IndexState::Ready);
    let after = block_on(workspace.file_completions("main", 8)).expect("a search");
    assert_eq!(after[0].path, "main.rs");
}

#[test]
fn starting_the_index_in_the_background_does_not_wait_for_the_build() {
    let workspace = indexed_workspace();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let started = std::time::Instant::now();

    workspace.start_index_with(
        Box::new(move |job| {
            gate.recv().expect("the test releases the build");
            block_on(job.run())
        }),
        || {},
    );

    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "the caller got control back while the build was still blocked"
    );
    release.send(()).expect("the build is waiting");
}

#[test]
fn a_build_made_stale_by_a_newer_one_is_not_installed() {
    let files: Arc<dyn FileSystem> = Arc::new(MemoryFileSystem::new().with_directory("/w").with_file("/w/main.rs", ""));
    let mut workspace = WorkspaceRuntime::new(root("/w"), WorkspaceAccess::empty(false), files, true);
    let stale = workspace.begin_index_load().expect("a load");
    let current = workspace.begin_index_load().expect("a load");
    assert!(!workspace.finish_index_load(block_on(stale.run())));
    assert_eq!(workspace.index_state(), IndexState::Loading);
    assert!(workspace.finish_index_load(block_on(current.run())));
    assert_eq!(workspace.index_state(), IndexState::Ready);
}
