//! Read-only calls that share the tool-roles thread overlap while each waits
//! on a slow filesystem, rather than taking turns.

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_host::{DirectoryChildrenBatch, EntryState, FsError, StagedFile};

use super::cancellation_test_support as support;
use super::*;
use crate::tool_role::{ToolRoleCall, ToolRolePre, ToolRoleState, load_tool_component};

/// How long the filesystem takes to answer one listing.
const LISTING: Duration = Duration::from_millis(400);

/// Calls in the one read group.
const CALLS: usize = 4;

/// How long a blocking listing waits for the rest of the group before it
/// gives up and answers alone.
const GATHER: Duration = Duration::from_secs(5);

/// Counts the listings in flight and the most seen at once.
#[derive(Default)]
struct InFlight {
    now: AtomicUsize,
    most: AtomicUsize,
    /// How many blocking listings have arrived, guarded for [`Self::arrival`].
    arrived: Mutex<usize>,
    arrival: Condvar,
}

/// How a listing waits on the filesystem.
#[derive(Clone, Copy)]
enum Wait {
    /// Its future pends and is woken from another thread, as a host tree
    /// whose futures really yield.
    Yields,
    /// It blocks the polling thread inside its async fn, as a native syscall
    /// does, until every listing of the group has arrived or [`GATHER`]
    /// passes.
    Blocks,
}

/// A directory whose listing waits on the filesystem the way `wait` says.
#[derive(Clone)]
struct SlowDirectory {
    in_flight: Arc<InFlight>,
    wait: Wait,
}

impl SlowDirectory {
    async fn slowly(&self) {
        let now = self.in_flight.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.in_flight.most.fetch_max(now, Ordering::SeqCst);
        match self.wait {
            Wait::Yields => {
                let (done, answered) = futures_channel::oneshot::channel();
                std::thread::spawn(move || {
                    std::thread::sleep(LISTING);
                    let _ = done.send(());
                });
                let _ = answered.await;
            }
            Wait::Blocks => {
                let mut arrived = self.in_flight.arrived.lock().unwrap();
                *arrived += 1;
                self.in_flight.arrival.notify_all();
                let _ = self
                    .in_flight
                    .arrival
                    .wait_timeout_while(arrived, GATHER, |arrived| *arrived < CALLS)
                    .unwrap();
            }
        }
        self.in_flight.now.fetch_sub(1, Ordering::SeqCst);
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

/// Runs one read group of [`CALLS`] listings on one current-thread runtime,
/// as the tool-roles thread does, and returns the most that were waiting on
/// the filesystem at once.
fn most_listings_at_once(wait: Wait) -> usize {
    let artifact = support::required_component("trogonai-list-files-tool.wasm");
    let engine = crate::engine().unwrap();
    let component = load_tool_component(&engine, &artifact).unwrap();
    let pre = ToolRolePre::new(&engine, &component).unwrap();
    let in_flight = Arc::new(InFlight::default());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let runs = runtime.block_on(futures_util::future::join_all((0..CALLS).map(|index| {
        let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
        // Admission is privileged fixture setup; the guest and the host
        // imports it calls are the real ones.
        state.files.roots.insert(
            "main".into(),
            Arc::new(SlowDirectory {
                in_flight: Arc::clone(&in_flight),
                wait,
            }),
        );
        pre.describe_and_call(state, list_call(index))
    })));
    for run in runs {
        let outcome = run.unwrap().outcome.unwrap();
        assert!(outcome.content.contains("note.txt"), "{}", outcome.content);
    }
    in_flight.most.load(Ordering::SeqCst)
}

/// A listing that waits on the filesystem must let the group's other calls
/// run meanwhile. Every listing waiting at once is the proof; a wall-clock
/// bound would add nothing but a flake under a loaded runner.
#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-list-files-tool.wasm"
)]
#[test]
fn a_read_group_of_listings_overlaps_on_one_thread() {
    let most = most_listings_at_once(Wait::Yields);
    assert_eq!(
        most, CALLS,
        "every listing in the group must be waiting on the filesystem at once"
    );
}

/// The native tree blocks inside its async fns. Its syscalls must not run on
/// the thread the group shares, or the first one holds up every other call.
#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-list-files-tool.wasm"
)]
#[test]
fn a_read_group_of_blocking_listings_overlaps_on_one_thread() {
    let most = most_listings_at_once(Wait::Blocks);
    assert_eq!(
        most, CALLS,
        "a listing that blocks its thread must not keep the group's other listings from starting"
    );
}
