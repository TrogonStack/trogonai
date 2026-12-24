use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::task::{Poll, Waker};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use trogonai_harness_host::{
    DirectoryChildrenBatch, EntryState, FsError, HandlePathUnavailableError, Metadata, StagedFile,
};

use super::cancellation_test_support as support;
use super::*;
use crate::tool_role::bindings::trogonstack::trogonai_tool::types::CallError;
use crate::tool_role::{ToolRoleCall, ToolRoleState, describe_and_call, load_tool_component};

const MARKER: &str = "GREP_MIDSCAN_MATCH";

struct FixtureRoot(PathBuf);

impl FixtureRoot {
    fn new() -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("trogonai-grep-midscan-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).unwrap();
        for name in ["a-first.txt", "b-held.txt", "c-later.txt"] {
            fs::write(path.join(name), format!("{MARKER}\n")).unwrap();
        }
        Self(fs::canonicalize(path).unwrap())
    }
}

impl Drop for FixtureRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Gate {
    entered: mpsc::Sender<()>,
    notice: tokio::sync::Notify,
    claimed: AtomicBool,
    released: AtomicBool,
    fresh_started: AtomicBool,
    waker: Mutex<Option<Waker>>,
    original_paths: Mutex<Vec<PathBuf>>,
    first_read: AtomicBool,
    future_drops: AtomicUsize,
    original_opened: AtomicUsize,
    original_closed: AtomicUsize,
}

impl Gate {
    async fn hold(self: &Arc<Self>) {
        struct Waiting(Arc<Gate>);
        impl Drop for Waiting {
            fn drop(&mut self) {
                self.0.future_drops.fetch_add(1, Ordering::SeqCst);
            }
        }
        let _waiting = Waiting(Arc::clone(self));
        self.entered.send(()).expect("controller remains alive");
        self.notice.notify_one();
        std::future::poll_fn(|cx| {
            *self.waker.lock().unwrap() = Some(cx.waker().clone());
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
        self.notice.notify_one();
        if let Some(waker) = self.waker.lock().unwrap().take() {
            waker.wake();
        }
    }
}

struct HeldDirectory {
    inner: Arc<dyn Directory>,
    gate: Arc<Gate>,
}

#[async_trait]
impl Directory for HeldDirectory {
    fn as_any(&self) -> &dyn Any {
        self
    }

    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(Self {
            inner: Arc::from(self.inner.duplicate().await?),
            gate: Arc::clone(&self.gate),
        }))
    }

    async fn open_child(&self, name: &str) -> Result<Child, FsError> {
        match self.inner.open_child(name).await? {
            Child::Directory(inner) => Ok(Child::Directory(Box::new(Self {
                inner: Arc::from(inner),
                gate: Arc::clone(&self.gate),
            }))),
            other => Ok(other),
        }
    }

    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError> {
        self.inner.child_identity(name).await
    }

    async fn read_child_link(&self, name: &str) -> Result<PathBuf, FsError> {
        self.inner.read_child_link(name).await
    }

    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        self.inner.children().await
    }

    async fn children_bounded(&self, limit: DirectoryEntryLimit) -> Result<DirectoryChildrenBatch, FsError> {
        self.inner.children_bounded(limit).await
    }

    async fn read_child_prefix(&self, name: &str, limit: usize) -> Result<Vec<u8>, FsError> {
        self.inner.read_child_prefix(name, limit).await
    }

    async fn open_read_only_regular(
        &self,
        path: &Path,
        policy: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        let original = !self.gate.fresh_started.load(Ordering::SeqCst);
        if original {
            self.gate.original_paths.lock().unwrap().push(path.to_path_buf());
            if path == Path::new("b-held.txt") && !self.gate.claimed.swap(true, Ordering::SeqCst) {
                self.gate.hold().await;
            }
        }
        let inner = self.inner.open_read_only_regular(path, policy).await?;
        if original {
            self.gate.original_opened.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Box::new(TrackedFile {
            inner,
            gate: Arc::clone(&self.gate),
            original,
            first: path == Path::new("a-first.txt"),
        }))
    }

    async fn identity(&self) -> Result<FileIdentity, FsError> {
        self.inner.identity().await
    }
    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        self.inner.child_state(name).await
    }
    async fn create_child_dir(&self, _: &str) -> Result<(), FsError> {
        panic!("search must not mutate")
    }
    async fn remove_child_dir(&self, _: &str) -> Result<(), FsError> {
        panic!("search must not mutate")
    }
    async fn remove_child_file(&self, _: &str) -> Result<(), FsError> {
        panic!("search must not mutate")
    }
    async fn create_child_file(&self, _: &str, _: FilePermissions) -> Result<Box<dyn StagedFile>, FsError> {
        panic!("search must not mutate")
    }
    async fn rename_child(&self, _: &str, _: &str) -> Result<(), FsError> {
        panic!("search must not mutate")
    }
    async fn rename_child_to(&self, _: &str, _: &dyn Directory, _: &str, _: bool) -> Result<(), FsError> {
        panic!("search must not mutate")
    }
}

struct TrackedFile {
    inner: Box<dyn OpenedRegularFile>,
    gate: Arc<Gate>,
    original: bool,
    first: bool,
}

impl Drop for TrackedFile {
    fn drop(&mut self) {
        if self.original {
            self.gate.original_closed.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[async_trait]
impl OpenedRegularFile for TrackedFile {
    async fn metadata(&self) -> Result<Metadata, FsError> {
        self.inner.metadata().await
    }
    async fn state(&self) -> Result<EntryState, FsError> {
        self.inner.state().await
    }
    async fn path_evidence(&self) -> Result<PathBuf, HandlePathUnavailableError> {
        self.inner.path_evidence().await
    }
    async fn read_range(&self, offset: u64, limit: usize) -> Result<Vec<u8>, FsError> {
        let bytes = self.inner.read_range(offset, limit).await?;
        if self.original && self.first && bytes.windows(MARKER.len()).any(|window| window == MARKER.as_bytes()) {
            self.gate.first_read.store(true, Ordering::SeqCst);
        }
        Ok(bytes)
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
                joined.expect("driver joined after its held acquisition was released");
            }
        }
    }
}

fn grep_call(turn: u64, id: &str) -> ToolRoleCall {
    ToolRoleCall {
        session: "midscan-grep".into(),
        turn,
        call: id.into(),
        workspaces: vec!["main".into()],
        max_input_bytes: 1024,
        max_result_bytes: 4096,
        deadline_after: Some(Duration::from_secs(30)),
        name: "grep_files".into(),
        input_json: format!(r#"{{"pattern":"{MARKER}"}}"#),
    }
}

#[derive(Debug)]
struct Receipt {
    cancelled: bool,
    open_resources: usize,
    invocation_resources: usize,
    future_drops: usize,
    opened: usize,
    closed: usize,
    original_paths: Vec<PathBuf>,
    fresh_content: String,
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-grep-tool.wasm")]
#[test]
fn built_grep_cancels_a_discovered_candidate_open_and_joins_its_scan_before_returning() {
    let artifact = support::required_component("trogonai-grep-tool.wasm");
    let engine = crate::engine().unwrap();
    let component = load_tool_component(&engine, &artifact).unwrap();
    let root = FixtureRoot::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let gate = Arc::new(Gate {
        entered: entered_tx,
        notice: tokio::sync::Notify::new(),
        claimed: AtomicBool::new(false),
        released: AtomicBool::new(false),
        fresh_started: AtomicBool::new(false),
        waker: Mutex::new(None),
        original_paths: Mutex::new(Vec::new()),
        first_read: AtomicBool::new(false),
        future_drops: AtomicUsize::new(0),
        original_opened: AtomicUsize::new(0),
        original_closed: AtomicUsize::new(0),
    });
    let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
    state.files.admit("main", &root.0).unwrap();
    let directory = state.files.roots.remove("main").unwrap();
    // Keep native discovery and root paths; wrap only the admitted descriptor operations.
    state.files.roots.insert(
        "main".into(),
        Arc::new(HeldDirectory {
            inner: directory,
            gate: Arc::clone(&gate),
        }),
    );
    let cancel = state.cancellation();
    let (done_tx, done_rx) = mpsc::channel();
    let (sibling_tx, sibling_rx) = mpsc::channel();
    let worker_gate = Arc::clone(&gate);
    let thread = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap()
            .block_on(async move {
                let sibling_gate = Arc::clone(&worker_gate);
                let sibling = tokio::spawn(async move {
                    sibling_gate.notice.notified().await;
                    sibling_tx.send(()).unwrap();
                });
                let mut first = describe_and_call(&engine, &component, state, grep_call(1, "grep-1"))
                    .await
                    .unwrap();
                // With one blocking slot, this cannot finish while the original producer still owns it.
                tokio::task::spawn_blocking(|| ()).await.unwrap();
                let mut receipt = Receipt {
                    cancelled: matches!(&first.outcome, Err(CallError::Cancelled)),
                    open_resources: first.state.files.open_file_count(),
                    invocation_resources: first.state.invocation.resource_count(),
                    future_drops: worker_gate.future_drops.load(Ordering::SeqCst),
                    opened: worker_gate.original_opened.load(Ordering::SeqCst),
                    closed: worker_gate.original_closed.load(Ordering::SeqCst),
                    original_paths: worker_gate.original_paths.lock().unwrap().clone(),
                    fresh_content: String::new(),
                };
                worker_gate.fresh_started.store(true, Ordering::SeqCst);
                let fresh = describe_and_call(
                    &engine,
                    &component,
                    first.state.with_cancellation(CancelToken::new()),
                    grep_call(2, "grep-2"),
                )
                .await
                .unwrap();
                let outcome = fresh.outcome.expect("fresh search succeeds");
                assert!(!outcome.is_error);
                receipt.fresh_content = outcome.content;
                drop(fresh.state);
                sibling.await.unwrap();
                done_tx.send(receipt).unwrap();
            });
    });
    let worker = Worker {
        gate: Arc::clone(&gate),
        thread: Some(thread),
    };
    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("actual grep reached the held discovered candidate");
    assert!(
        gate.first_read.load(Ordering::SeqCst),
        "fixture must read the earlier matching file before holding the next candidate"
    );
    assert_eq!(
        *gate.original_paths.lock().unwrap(),
        vec![PathBuf::from("a-first.txt"), PathBuf::from("b-held.txt")]
    );
    sibling_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("search acquisition must leave its calling executor runnable");
    cancel.cancel();
    let completed = done_rx.recv_timeout(Duration::from_secs(10));
    let before_release = completed.is_ok();
    let was_released = gate.released.load(Ordering::SeqCst);
    drop(worker);
    assert!(
        before_release && !was_released,
        "cancelled scan, blocking-slot sentinel, cleanup and fresh work must finish before releasing the original acquisition"
    );
    let receipt = completed.unwrap();
    assert!(
        receipt.cancelled,
        "no partial successful outcome may escape: {receipt:?}"
    );
    assert_eq!(receipt.open_resources, 0, "{receipt:?}");
    assert_eq!(receipt.invocation_resources, 0, "{receipt:?}");
    assert_eq!(receipt.future_drops, 1, "{receipt:?}");
    assert_eq!(receipt.opened, 1, "{receipt:?}");
    assert_eq!(receipt.closed, receipt.opened, "{receipt:?}");
    assert_eq!(
        receipt.original_paths,
        vec![PathBuf::from("a-first.txt"), PathBuf::from("b-held.txt")],
        "no later candidate may open after cancellation"
    );
    for name in ["a-first.txt", "b-held.txt", "c-later.txt", MARKER] {
        assert!(
            receipt.fresh_content.contains(name),
            "fresh scan did not return {name}: {receipt:?}"
        );
    }
}
