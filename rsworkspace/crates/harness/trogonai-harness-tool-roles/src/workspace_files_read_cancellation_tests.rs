use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, mpsc};
use std::task::{Poll, Waker};
use std::thread::JoinHandle;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_host::{EntryState, FsError, HandlePathUnavailableError, Metadata, StagedFile};

use super::cancellation_test_support as support;
use super::*;
use crate::tool_role::bindings::trogonstack::trogonai_tool::types::CallError;
use crate::tool_role::{ToolRoleCall, ToolRoleState, describe_and_call, load_tool_component};

const CONTENT: &[u8] = b"held payload";

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeldOperation {
    Open,
    Read,
    BlockingRead,
}

struct Gate {
    operation: HeldOperation,
    claimed: AtomicBool,
    released: AtomicBool,
    waker: Mutex<Option<Waker>>,
    blocking: (Mutex<bool>, Condvar),
    entered: mpsc::Sender<()>,
    notice: tokio::sync::Notify,
    future_drops: AtomicUsize,
    original_file_drops: AtomicUsize,
    opens: AtomicUsize,
    original_reads: AtomicUsize,
    /// Signalled whenever a drop counter changes, so a test can wait for a drop that
    /// happens on another thread instead of sampling the counter at an arbitrary instant.
    dropped: (Mutex<()>, Condvar),
}

impl Gate {
    fn note_drop(&self) {
        let _held = self.dropped.0.lock().unwrap();
        self.dropped.1.notify_all();
    }

    /// Waits until the held future and the original handle have dropped as often as
    /// `handles` says, or the bound passes. The read runs on a blocking-pool thread, so
    /// cancelling the guest call returns before that thread has dropped them.
    fn wait_for_drops(&self, handles: usize) {
        let settled = |gate: &Self| {
            gate.future_drops.load(Ordering::SeqCst) >= 1 && gate.original_file_drops.load(Ordering::SeqCst) >= handles
        };
        let guard = self.dropped.0.lock().unwrap();
        let _ = self
            .dropped
            .1
            .wait_timeout_while(guard, Duration::from_secs(5), |()| !settled(self))
            .unwrap();
    }

    async fn hold(self: &Arc<Self>) {
        struct Held(Arc<Gate>);
        impl Drop for Held {
            fn drop(&mut self) {
                self.0.future_drops.fetch_add(1, Ordering::SeqCst);
                self.0.note_drop();
            }
        }
        let _held = Held(Arc::clone(self));
        self.entered.send(()).expect("controller alive");
        self.notice.notify_one();
        if self.operation == HeldOperation::BlockingRead {
            let (lock, ready) = &self.blocking;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = ready.wait(released).unwrap();
            }
            return;
        }
        std::future::poll_fn(|cx| {
            let mut waker = self.waker.lock().unwrap();
            *waker = Some(cx.waker().clone());
            if self.released.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        *self.blocking.0.lock().unwrap() = true;
        self.blocking.1.notify_all();
        if let Some(waker) = self.waker.lock().unwrap().take() {
            waker.wake();
        }
    }
}

#[derive(Clone)]
struct HeldDirectory(Arc<Gate>);

#[async_trait]
impl Directory for HeldDirectory {
    fn as_any(&self) -> &dyn Any {
        self
    }
    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(self.clone()))
    }
    async fn open_read_only_regular(
        &self,
        path: &Path,
        policy: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        assert_eq!(path, Path::new("note.txt"));
        assert_eq!(policy, FinalSymlinkPolicy::NoFollow);
        let id = self.0.opens.fetch_add(1, Ordering::SeqCst) + 1;
        if self.0.operation == HeldOperation::Open && !self.0.claimed.swap(true, Ordering::SeqCst) {
            self.0.hold().await;
        }
        Ok(Box::new(HeldFile {
            gate: Arc::clone(&self.0),
            id,
        }))
    }
    async fn open_child(&self, _: &str) -> Result<Child, FsError> {
        panic!("unexpected child open")
    }

    async fn child_identity(&self, _: &str) -> Result<FileIdentity, FsError> {
        panic!("unexpected child identity")
    }

    async fn read_child_link(&self, _: &str) -> Result<std::path::PathBuf, FsError> {
        panic!("unexpected link read")
    }

    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        panic!("eager inventory is forbidden")
    }

    async fn read_child_prefix(&self, _: &str, _: usize) -> Result<Vec<u8>, FsError> {
        panic!("unexpected child read")
    }

    async fn identity(&self) -> Result<FileIdentity, FsError> {
        Ok(FileIdentity {
            birth: trogonai_harness_types::FileBirth::Unreported,
            device: 1,
            inode: 1,
            kind: FileKind::Directory,
        })
    }

    async fn child_state(&self, _: &str) -> Result<EntryState, FsError> {
        panic!("unexpected child state")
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

struct HeldFile {
    gate: Arc<Gate>,
    id: usize,
}
impl Drop for HeldFile {
    fn drop(&mut self) {
        if self.id == 1 {
            self.gate.original_file_drops.fetch_add(1, Ordering::SeqCst);
            self.gate.note_drop();
        }
    }
}

#[async_trait]
impl OpenedRegularFile for HeldFile {
    async fn metadata(&self) -> Result<Metadata, FsError> {
        Ok(Metadata {
            is_dir: false,
            is_file: true,
            len: CONTENT.len() as u64,
            modified: None,
        })
    }
    async fn state(&self) -> Result<EntryState, FsError> {
        Ok(EntryState {
            identity: FileIdentity {
                birth: trogonai_harness_types::FileBirth::Unreported,
                device: 1,
                inode: 2,
                kind: FileKind::File,
            },
            size: CONTENT.len() as u64,
            names: 1,
            permissions: FilePermissions::DEFAULT_FILE,
        })
    }
    async fn path_evidence(&self) -> Result<PathBuf, HandlePathUnavailableError> {
        Ok(PathBuf::from("/workspace/note.txt"))
    }
    async fn read_range(&self, offset: u64, limit: usize) -> Result<Vec<u8>, FsError> {
        if self.id == 1 && limit == 4 {
            self.gate.original_reads.fetch_add(1, Ordering::SeqCst);
            if matches!(self.gate.operation, HeldOperation::Read | HeldOperation::BlockingRead)
                && !self.gate.claimed.swap(true, Ordering::SeqCst)
            {
                self.gate.hold().await;
            }
        }
        let start = usize::try_from(offset).unwrap().min(CONTENT.len());
        Ok(CONTENT[start..CONTENT.len().min(start + limit)].to_vec())
    }
}

struct Worker {
    gate: Arc<Gate>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.gate.release();
        if let Some(thread) = self.thread.take() {
            let joined = thread.join();
            if !std::thread::panicking() {
                joined.expect("bounded guest worker joined after releasing its only held backend");
            }
        }
    }
}

fn read_call() -> ToolRoleCall {
    ToolRoleCall {
        session: "held-read".into(),
        turn: 1,
        call: "t-read".into(),
        workspaces: vec!["main".into()],
        max_input_bytes: 1024,
        max_result_bytes: 1024,
        deadline_after: Some(Duration::from_secs(5)),
        name: "read_file".into(),
        input_json: r#"{"path":"note.txt"}"#.into(),
    }
}

fn check_pending_read(operation: HeldOperation) {
    let artifact = support::required_component("trogonai-workspace-read-tool.wasm");
    let engine = crate::engine().unwrap();
    let component = load_tool_component(&engine, &artifact).unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let gate = Arc::new(Gate {
        operation,
        claimed: AtomicBool::new(false),
        released: AtomicBool::new(false),
        waker: Mutex::new(None),
        blocking: (Mutex::new(false), Condvar::new()),
        entered: entered_tx,
        notice: tokio::sync::Notify::new(),
        future_drops: AtomicUsize::new(0),
        original_file_drops: AtomicUsize::new(0),
        opens: AtomicUsize::new(0),
        original_reads: AtomicUsize::new(0),
        dropped: (Mutex::new(()), Condvar::new()),
    });
    let mut state = ToolRoleState::new(WorkspaceFileLimits {
        read_bytes: 4,
        ..WorkspaceFileLimits::default()
    });
    // Admission is privileged fixture setup; the actual guest and host imports remain in use.
    state
        .files
        .roots
        .insert("main".into(), Arc::new(HeldDirectory(Arc::clone(&gate))));
    let cancel = state.cancellation();
    let (done_tx, done_rx) = mpsc::channel();
    let (sibling_tx, sibling_rx) = mpsc::channel();
    let worker_gate = Arc::clone(&gate);
    let thread = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let sibling_gate = Arc::clone(&worker_gate);
                let sibling = tokio::spawn(async move {
                    sibling_gate.notice.notified().await;
                    sibling_tx.send(()).unwrap();
                });
                let mut run = describe_and_call(&engine, &component, state, read_call())
                    .await
                    .unwrap();
                let cancelled = matches!(run.outcome, Err(CallError::Cancelled));
                let open_files = run.state.files.open_file_count();
                let invocation_resources = run.state.invocation.resource_count();
                let mut fresh_call = read_call();
                fresh_call.turn = 2;
                fresh_call.call = "u-read".into();
                let fresh = describe_and_call(
                    &engine,
                    &component,
                    run.state.with_cancellation(CancelToken::new()),
                    fresh_call,
                )
                .await
                .unwrap();
                let fresh_content = fresh.outcome.as_ref().unwrap().content.clone();
                drop(fresh);
                sibling.await.unwrap();
                done_tx
                    .send((cancelled, open_files, invocation_resources, fresh_content))
                    .unwrap();
            });
    });
    let worker = Worker {
        gate: Arc::clone(&gate),
        thread: Some(thread),
    };
    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("real guest entered held backend");
    let blocking = operation == HeldOperation::BlockingRead;
    let sibling_progressed = !blocking && sibling_rx.recv_timeout(Duration::from_secs(2)).is_ok();
    cancel.cancel();
    if blocking {
        gate.release();
    }
    let completed = done_rx.recv_timeout(Duration::from_secs(2));
    gate.wait_for_drops(usize::from(operation != HeldOperation::Open));
    let dropped_before_release = gate.future_drops.load(Ordering::SeqCst);
    let handles_before_release = gate.original_file_drops.load(Ordering::SeqCst);
    let original_reads = gate.original_reads.load(Ordering::SeqCst);
    let completed_before_release = completed.is_ok();
    drop(worker);
    assert!(
        blocking || sibling_progressed,
        "held host future must yield to a sibling on the same executor"
    );
    assert!(
        completed_before_release,
        "typed cancellation and fresh work must finish before releasing held I/O"
    );
    let (cancelled, open_files, invocation_resources, content) = completed.unwrap();
    assert_eq!(
        invocation_resources, 0,
        "abandoned invocation and tool authority must be released"
    );
    assert!(cancelled, "no raw file content may be published after cancellation");
    assert_eq!(open_files, 0, "abandoned guest resources must be released");
    assert_eq!(
        dropped_before_release, 1,
        "held backend future must actually be dropped"
    );
    assert_eq!(handles_before_release, usize::from(operation != HeldOperation::Open));
    if !blocking {
        assert_eq!(
            original_reads,
            usize::from(operation != HeldOperation::Open),
            "no later window may start after cancellation"
        );
    }
    assert_eq!(
        content,
        format!(
            "<path>note.txt</path>\n<content>\n1: {}\n</content>",
            std::str::from_utf8(CONTENT).expect("the fixture is text")
        )
    );
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[test]
fn built_read_cancels_a_pending_open_without_blocking_its_executor() {
    check_pending_read(HeldOperation::Open);
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[test]
fn built_read_cancels_a_pending_data_read_and_releases_its_handle() {
    check_pending_read(HeldOperation::Read);
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[test]
fn built_read_does_not_publish_content_after_a_cancelled_blocking_read_returns() {
    check_pending_read(HeldOperation::BlockingRead);
}

fn unheld_directory() -> HeldDirectory {
    let (entered, _) = mpsc::channel();
    HeldDirectory(Arc::new(Gate {
        operation: HeldOperation::Read,
        claimed: AtomicBool::new(true),
        released: AtomicBool::new(true),
        waker: Mutex::new(None),
        blocking: (Mutex::new(false), Condvar::new()),
        entered,
        notice: tokio::sync::Notify::new(),
        future_drops: AtomicUsize::new(0),
        original_file_drops: AtomicUsize::new(0),
        opens: AtomicUsize::new(0),
        original_reads: AtomicUsize::new(0),
        dropped: (Mutex::new(()), Condvar::new()),
    }))
}

fn admitted_files() -> WorkspaceFiles {
    let mut files = WorkspaceFiles::new(WorkspaceFileLimits::default(), |_| false);
    files.roots.insert("main".into(), Arc::new(unheld_directory()));
    files
}

#[test]
fn cancelling_one_read_scope_preserves_preexisting_open_resources() {
    let mut files = admitted_files();
    let prior = files.open("main", "note.txt").unwrap();
    let scope = files.read_scope();
    let current = files.open("main", "note.txt").unwrap();
    files.release_reads_since(scope).unwrap();
    assert_eq!(files.open_file_count(), 1);
    assert_eq!(
        files.opened_metadata(&current),
        Err(WorkspaceFileError::InvalidResource)
    );
    assert!(files.opened_metadata(&prior).is_ok());
    files.drop_file(prior).unwrap();
    assert_eq!(files.open_file_count(), 0);
}

#[test]
fn a_reused_resource_index_cannot_publish_a_prepared_read_from_its_predecessor() {
    let mut files = admitted_files();
    let original = files.open("main", "note.txt").unwrap();
    let prepared = files.prepare_read(original.rep()).unwrap();
    let original_rep = original.rep();
    files.drop_file(original).unwrap();
    let replacement = files.open("main", "note.txt").unwrap();
    assert_eq!(replacement.rep(), original_rep);
    assert_eq!(files.validate_read(&prepared), Err(WorkspaceFileError::InvalidResource));
    assert!(files.opened_metadata(&replacement).is_ok());
}

#[test]
fn a_replaced_root_cannot_publish_an_open_prepared_under_its_predecessor() {
    let mut files = admitted_files();
    let prepared = files.prepare_open("main".into(), "note.txt".into()).unwrap();
    let (file, metadata) = block_on(prepared.open()).unwrap();
    files.roots.insert("main".into(), Arc::new(unheld_directory()));
    assert!(matches!(
        files.finish_open(&prepared, file, metadata.revision),
        Err(WorkspaceFileError::PermissionDenied)
    ));
    assert_eq!(files.open_file_count(), 0);
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn a_built_read_cannot_turn_an_unadmitted_root_into_file_authority() {
    let artifact = support::required_component("trogonai-workspace-read-tool.wasm");
    let engine = crate::engine().unwrap();
    let component = load_tool_component(&engine, &artifact).unwrap();
    let directory = unheld_directory();
    let counts = Arc::clone(&directory.0);
    let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
    state.files.roots.insert("main".into(), Arc::new(directory));
    let mut call = read_call();
    call.workspaces = vec!["foreign".into()];
    let run = describe_and_call(&engine, &component, state, call).await.unwrap();
    assert!(matches!(run.outcome, Err(CallError::Denied(_))));
    assert_eq!(counts.opens.load(Ordering::SeqCst), 0);
    assert_eq!(run.state.files.open_file_count(), 0);
}
