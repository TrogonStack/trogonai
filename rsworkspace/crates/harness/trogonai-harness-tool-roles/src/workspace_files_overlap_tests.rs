//! Read-only calls that share the tool-roles thread overlap while each waits
//! on a slow filesystem, rather than taking turns.

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use trogonai_harness_host::{DirectoryChildrenBatch, EntryState, FsError, StagedFile};

use super::cancellation_test_support as support;
use super::*;
use crate::tool_role::{ToolRoleCall, ToolRolePre, ToolRoleState, load_tool_component};

/// How long the filesystem takes to answer one listing.
const LISTING: Duration = Duration::from_millis(400);

/// Calls in the one read group.
const CALLS: usize = 4;

/// Counts the listings in flight and the most seen at once.
#[derive(Default)]
struct InFlight {
    now: AtomicUsize,
    most: AtomicUsize,
}

/// A directory whose listing answers after [`LISTING`], waking its waiter from
/// another thread so the wait itself holds no executor.
#[derive(Clone)]
struct SlowDirectory(Arc<InFlight>);

impl SlowDirectory {
    async fn slowly(&self) {
        let now = self.0.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.0.most.fetch_max(now, Ordering::SeqCst);
        let (done, answered) = futures_channel::oneshot::channel();
        std::thread::spawn(move || {
            std::thread::sleep(LISTING);
            let _ = done.send(());
        });
        let _ = answered.await;
        self.0.now.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl Directory for SlowDirectory {
    fn as_any(&self) -> &dyn Any {
        self
    }
    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(self.clone()))
    }
    async fn open_read_only_regular(
        &self,
        _: &Path,
        _: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        panic!("a listing opens no file")
    }
    async fn open_child(&self, _: &str) -> Result<Child, FsError> {
        panic!("the listing is of the root")
    }
    async fn child_identity(&self, _: &str) -> Result<FileIdentity, FsError> {
        panic!("a listing reads no child")
    }
    async fn read_child_link(&self, _: &str) -> Result<PathBuf, FsError> {
        panic!("a listing reads no link")
    }
    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        panic!("eager inventory is forbidden")
    }
    async fn children_bounded(&self, _: DirectoryEntryLimit) -> Result<DirectoryChildrenBatch, FsError> {
        self.slowly().await;
        Ok(DirectoryChildrenBatch::new(
            vec![ChildEntry {
                name: "note.txt".into(),
                kind: FileKind::File,
            }],
            1,
            DirectoryCoverage::Complete,
        ))
    }
    async fn read_child_prefix(&self, _: &str, _: usize) -> Result<Vec<u8>, FsError> {
        panic!("a listing reads no child")
    }
    async fn identity(&self) -> Result<FileIdentity, FsError> {
        Ok(FileIdentity {
            birth: FileBirth::Unreported,
            device: 1,
            inode: 1,
            kind: FileKind::Directory,
        })
    }
    async fn child_state(&self, _: &str) -> Result<EntryState, FsError> {
        panic!("a listing reads no child")
    }
    async fn create_child_dir(&self, _: &str) -> Result<(), FsError> {
        panic!("unexpected mutation")
    }
    async fn remove_child_dir(&self, _: &str) -> Result<(), FsError> {
        panic!("unexpected mutation")
    }
    async fn remove_child_file(&self, _: &str) -> Result<(), FsError> {
        panic!("unexpected mutation")
    }
    async fn create_child_file(&self, _: &str, _: FilePermissions) -> Result<Box<dyn StagedFile>, FsError> {
        panic!("unexpected mutation")
    }
    async fn rename_child(&self, _: &str, _: &str) -> Result<(), FsError> {
        panic!("unexpected mutation")
    }
    async fn rename_child_to(&self, _: &str, _: &dyn Directory, _: &str, _: bool) -> Result<(), FsError> {
        panic!("unexpected mutation")
    }
}

fn list_call(index: usize) -> ToolRoleCall {
    ToolRoleCall {
        session: "overlap".into(),
        turn: 1,
        call: format!("t-list-{index}"),
        workspaces: vec!["main".into()],
        max_input_bytes: 1024,
        max_result_bytes: 4096,
        deadline_after: Some(Duration::from_secs(30)),
        name: "list_files".into(),
        input_json: "{}".into(),
    }
}

/// The tool-roles thread runs every call of a read group on one
/// current-thread runtime. A listing that waits on the filesystem must let
/// the group's other calls run meanwhile, so the group takes about one
/// listing's time, not one per call.
#[test]
fn a_read_group_of_listings_overlaps_on_one_thread() {
    let Some(artifact) = support::required_component("trogonai-list-files-tool.wasm") else {
        return;
    };
    let engine = crate::engine().unwrap();
    let component = load_tool_component(&engine, &artifact).unwrap();
    let pre = ToolRolePre::new(&engine, &component).unwrap();
    let in_flight = Arc::new(InFlight::default());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let started = Instant::now();
    let runs = runtime.block_on(futures_util::future::join_all((0..CALLS).map(|index| {
        let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
        // Admission is privileged fixture setup; the guest and the host
        // imports it calls are the real ones.
        state
            .files
            .roots
            .insert("main".into(), Arc::new(SlowDirectory(Arc::clone(&in_flight))));
        pre.describe_and_call(state, list_call(index))
    })));
    let elapsed = started.elapsed();
    for run in runs {
        let outcome = run.unwrap().outcome.unwrap();
        assert!(outcome.content.contains("note.txt"), "{}", outcome.content);
    }
    assert_eq!(
        in_flight.most.load(Ordering::SeqCst),
        CALLS,
        "every listing in the group must be waiting on the filesystem at once"
    );
    assert!(
        elapsed < LISTING * 2,
        "{CALLS} listings of {LISTING:?} each took {elapsed:?}, not about one listing's time"
    );
}
