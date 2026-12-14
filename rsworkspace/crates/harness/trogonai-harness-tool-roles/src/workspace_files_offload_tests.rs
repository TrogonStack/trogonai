//! Admitting a call's workspace, staging a change and committing it walk the
//! tree on the blocking pool, never on the thread every call in flight on the
//! tool-roles worker shares.

use std::any::Any;
use std::sync::Mutex;
use std::thread::ThreadId;

use async_trait::async_trait;
use trogonai_harness_host::{DirectoryChildrenBatch, EntryState, FsError, StagedFile};
use trogonai_harness_host_native::NativeFileSystem;

use super::*;

type Threads = Arc<Mutex<Vec<ThreadId>>>;

fn note(threads: &Threads) {
    threads.lock().unwrap().push(std::thread::current().id());
}

/// The native tree, noting every thread that drives it.
struct WatchedTree(Threads);

#[async_trait]
impl DirectoryTree for WatchedTree {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        note(&self.0);
        Ok(Box::new(WatchedDirectory {
            directory: NativeDirectoryTree::new().root().await?,
            threads: Arc::clone(&self.0),
        }))
    }
}

struct WatchedDirectory {
    directory: Box<dyn Directory>,
    threads: Threads,
}

impl WatchedDirectory {
    fn wrap(&self, directory: Box<dyn Directory>) -> Box<dyn Directory> {
        Box::new(Self {
            directory,
            threads: Arc::clone(&self.threads),
        })
    }
}

#[async_trait]
impl Directory for WatchedDirectory {
    fn as_any(&self) -> &dyn Any {
        self
    }
    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        note(&self.threads);
        Ok(self.wrap(self.directory.duplicate().await?))
    }
    async fn open_child(&self, name: &str) -> Result<Child, FsError> {
        note(&self.threads);
        Ok(match self.directory.open_child(name).await? {
            Child::Directory(directory) => Child::Directory(self.wrap(directory)),
            other => other,
        })
    }
    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError> {
        note(&self.threads);
        self.directory.child_identity(name).await
    }
    async fn read_child_link(&self, name: &str) -> Result<PathBuf, FsError> {
        note(&self.threads);
        self.directory.read_child_link(name).await
    }
    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        note(&self.threads);
        self.directory.children().await
    }
    async fn children_bounded(&self, limit: DirectoryEntryLimit) -> Result<DirectoryChildrenBatch, FsError> {
        note(&self.threads);
        self.directory.children_bounded(limit).await
    }
    async fn read_child_prefix(&self, name: &str, limit: usize) -> Result<Vec<u8>, FsError> {
        note(&self.threads);
        self.directory.read_child_prefix(name, limit).await
    }
    async fn open_read_only_regular(
        &self,
        path: &Path,
        policy: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        note(&self.threads);
        self.directory.open_read_only_regular(path, policy).await
    }
    async fn identity(&self) -> Result<FileIdentity, FsError> {
        note(&self.threads);
        self.directory.identity().await
    }
    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        note(&self.threads);
        self.directory.child_state(name).await
    }
    async fn create_child_dir(&self, name: &str) -> Result<(), FsError> {
        note(&self.threads);
        self.directory.create_child_dir(name).await
    }
    async fn remove_child_dir(&self, name: &str) -> Result<(), FsError> {
        note(&self.threads);
        self.directory.remove_child_dir(name).await
    }
    async fn remove_child_file(&self, name: &str) -> Result<(), FsError> {
        note(&self.threads);
        self.directory.remove_child_file(name).await
    }
    async fn create_child_file(
        &self,
        name: &str,
        permissions: FilePermissions,
    ) -> Result<Box<dyn StagedFile>, FsError> {
        note(&self.threads);
        self.directory.create_child_file(name, permissions).await
    }
    async fn rename_child(&self, from: &str, to: &str) -> Result<(), FsError> {
        note(&self.threads);
        self.directory.rename_child(from, to).await
    }
    async fn rename_child_to(
        &self,
        from: &str,
        destination: &dyn Directory,
        to: &str,
        replace: bool,
    ) -> Result<(), FsError> {
        note(&self.threads);
        // The native tree only knows its own handles.
        let destination = destination
            .as_any()
            .downcast_ref::<Self>()
            .map_or(destination, |watched| watched.directory.as_ref());
        self.directory.rename_child_to(from, destination, to, replace).await
    }
}

/// Every step is driven from a current-thread runtime, as the tool-roles
/// worker drives a call, and each one walks the tree only from pool threads.
#[tokio::test(flavor = "current_thread")]
async fn admitting_staging_and_committing_walk_the_workspace_off_the_callers_thread() {
    let workspace = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(workspace.path()).unwrap();
    let threads: Threads = Arc::default();
    let mut files = WorkspaceFiles::new(WorkspaceFileLimits::default(), |_| true);
    files.set_host_files(Arc::new(WatchedTree(Arc::clone(&threads))), Arc::new(NativeFileSystem));
    let walked = || threads.lock().unwrap().len();

    let admitting = root.clone();
    let (mut files, admitted) = on_blocking_pool(move || {
        let admitted = files.admit("main", &admitting);
        (files, admitted)
    })
    .await
    .expect("admission answers");
    admitted.expect("the workspace is admitted");
    let admitting = walked();

    let change = WorkspaceChange::Write {
        target: MutationTarget {
            workspace_id: "main".to_owned(),
            relative_path: "a.txt".to_owned(),
            expected: Precondition::Absent,
        },
        bytes: b"written".to_vec(),
    };
    let staged = files.begin_stage(change).expect("the change is checked").walked().await;
    let staged = files.finish_stage(staged).expect("the change stages");
    let staging = walked();
    assert!(files.authorize(&staged).expect("the change is authorized"));
    let applied = files.begin_commit(&staged).expect("the commit starts").walked().await;
    files.finish_commit(applied).expect("the change commits");

    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"written");
    let caller = std::thread::current().id();
    let threads = threads.lock().unwrap().clone();
    assert!(
        admitting > 0 && staging > admitting && threads.len() > staging,
        "every step walks the tree: {threads:?}"
    );
    assert!(
        threads.iter().all(|thread| *thread != caller),
        "the caller's thread walked the tree"
    );
}

/// Stages and authorizes `change` in a fresh workspace whose mutation token is
/// `cancel`, answering the files and the staged change.
async fn authorized(
    root: &Path,
    cancel: &CancelToken,
    change: WorkspaceChange,
) -> (WorkspaceFiles, Resource<StagedChange>) {
    let mut files = WorkspaceFiles::new(WorkspaceFileLimits::default(), |_| true);
    files.set_mutation_cancellation(cancel.clone());
    files.admit("main", root).expect("the workspace is admitted");
    let staged = files.begin_stage(change).expect("the change is checked").walked().await;
    let staged = files.finish_stage(staged).expect("the change stages");
    assert!(files.authorize(&staged).expect("the change is authorized"));
    (files, staged)
}

fn target(relative_path: &str, expected: Precondition) -> MutationTarget {
    MutationTarget {
        workspace_id: "main".to_owned(),
        relative_path: relative_path.to_owned(),
        expected,
    }
}

fn names(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The revision of the file `root/name` as the workspace reports it.
fn revision(root: &Path, name: &str) -> WorkspaceRevision {
    let mut files = WorkspaceFiles::new(WorkspaceFileLimits::default(), |_| true);
    files.admit("main", root).expect("the workspace is admitted");
    files.stat("main", name).expect("the file is there").revision
}

/// The commit walk runs on the pool after `begin_commit` checked the token.
/// A call cancelled in that gap answers Cancelled and its change never lands,
/// not even as a leftover staged file or directory.
async fn assert_cancelled_commit_lands_nothing(change: impl FnOnce(&Path) -> WorkspaceChange) {
    let workspace = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(workspace.path()).unwrap();
    fs::write(root.join("a.txt"), b"kept").unwrap();
    let cancel = CancelToken::new();
    let (mut files, staged) = authorized(&root, &cancel, change(&root)).await;

    let pending = files.begin_commit(&staged).expect("the commit starts");
    cancel.cancel();
    let applied = pending.walked().await;

    assert!(matches!(applied, Err(WorkspaceFileError::Cancelled)), "{applied:?}");
    assert!(matches!(
        files.finish_commit(applied),
        Err(WorkspaceFileError::Cancelled)
    ));
    assert_eq!(names(&root), ["a.txt"], "the change landed");
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"kept");
}

#[tokio::test(flavor = "current_thread")]
async fn a_write_cancelled_after_its_commit_began_does_not_land() {
    assert_cancelled_commit_lands_nothing(|_| WorkspaceChange::Write {
        target: target("new.txt", Precondition::Absent),
        bytes: b"written".to_vec(),
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_copy_cancelled_after_its_commit_began_does_not_land() {
    assert_cancelled_commit_lands_nothing(|root| WorkspaceChange::Copy {
        source: target("a.txt", Precondition::Matches(revision(root, "a.txt"))),
        destination: target("new.txt", Precondition::Absent),
        permissions: CopyPermissions::HostDefaults,
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_removal_cancelled_after_its_commit_began_does_not_land() {
    assert_cancelled_commit_lands_nothing(|root| {
        WorkspaceChange::Remove(target("a.txt", Precondition::Matches(revision(root, "a.txt"))))
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_rename_cancelled_after_its_commit_began_does_not_land() {
    assert_cancelled_commit_lands_nothing(|root| WorkspaceChange::Rename {
        source: target("a.txt", Precondition::Matches(revision(root, "a.txt"))),
        destination: target("new.txt", Precondition::Absent),
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_directory_cancelled_after_its_commit_began_is_not_created() {
    assert_cancelled_commit_lands_nothing(|_| WorkspaceChange::CreateDirectory {
        target: target("new/inner", Precondition::Absent),
        parents: true,
    })
    .await;
}
