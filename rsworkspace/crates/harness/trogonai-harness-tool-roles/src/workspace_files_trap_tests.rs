use super::cancellation_test_support as support;
use super::*;
use crate::tool_role::{ToolRoleCall, ToolRoleState, describe_and_call, load_tool_component};
use async_trait::async_trait;
use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use trogonai_harness_host::{EntryState, FsError, HandlePathUnavailableError, Metadata, StagedFile};

#[derive(Default)]
struct Counts {
    opens: AtomicUsize,
    reads: AtomicUsize,
    drops: AtomicUsize,
}
struct ObservedDirectory {
    inner: Arc<dyn Directory>,
    counts: Arc<Counts>,
}
#[async_trait]
impl Directory for ObservedDirectory {
    fn as_any(&self) -> &dyn Any {
        self
    }
    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(Self {
            inner: Arc::from(self.inner.duplicate().await?),
            counts: Arc::clone(&self.counts),
        }))
    }
    async fn open_read_only_regular(
        &self,
        path: &Path,
        policy: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        let inner = self.inner.open_read_only_regular(path, policy).await?;
        self.counts.opens.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(ObservedFile {
            inner: Some(inner),
            counts: Arc::clone(&self.counts),
        }))
    }
    async fn open_child(&self, name: &str) -> Result<Child, FsError> {
        self.inner.open_child(name).await
    }

    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError> {
        self.inner.child_identity(name).await
    }

    async fn read_child_link(&self, name: &str) -> Result<std::path::PathBuf, FsError> {
        self.inner.read_child_link(name).await
    }

    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        self.inner.children().await
    }

    async fn read_child_prefix(&self, name: &str, limit: usize) -> Result<Vec<u8>, FsError> {
        self.inner.read_child_prefix(name, limit).await
    }

    async fn identity(&self) -> Result<FileIdentity, FsError> {
        self.inner.identity().await
    }

    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        self.inner.child_state(name).await
    }

    async fn create_child_dir(&self, name: &str) -> Result<(), FsError> {
        self.inner.create_child_dir(name).await
    }

    async fn remove_child_dir(&self, name: &str) -> Result<(), FsError> {
        self.inner.remove_child_dir(name).await
    }

    async fn remove_child_file(&self, name: &str) -> Result<(), FsError> {
        self.inner.remove_child_file(name).await
    }

    async fn create_child_file(
        &self,
        name: &str,
        permissions: FilePermissions,
    ) -> Result<Box<dyn StagedFile>, FsError> {
        self.inner.create_child_file(name, permissions).await
    }

    async fn rename_child(&self, from: &str, to: &str) -> Result<(), FsError> {
        self.inner.rename_child(from, to).await
    }
    async fn rename_child_to(
        &self,
        from: &str,
        target: &dyn Directory,
        to: &str,
        replace: bool,
    ) -> Result<(), FsError> {
        self.inner.rename_child_to(from, target, to, replace).await
    }
}

struct ObservedFile {
    inner: Option<Box<dyn OpenedRegularFile>>,
    counts: Arc<Counts>,
}
impl Drop for ObservedFile {
    fn drop(&mut self) {
        drop(self.inner.take());
        self.counts.drops.fetch_add(1, Ordering::SeqCst);
    }
}
#[async_trait]
impl OpenedRegularFile for ObservedFile {
    async fn metadata(&self) -> Result<Metadata, FsError> {
        self.inner.as_ref().unwrap().metadata().await
    }
    async fn state(&self) -> Result<EntryState, FsError> {
        self.inner.as_ref().unwrap().state().await
    }
    async fn path_evidence(&self) -> Result<PathBuf, HandlePathUnavailableError> {
        self.inner.as_ref().unwrap().path_evidence().await
    }
    async fn read_range(&self, offset: u64, limit: usize) -> Result<Vec<u8>, FsError> {
        let bytes = self.inner.as_ref().unwrap().read_range(offset, limit).await?;
        if offset == 0 && limit == 1 && bytes.len() == 1 {
            self.counts.reads.fetch_add(1, Ordering::SeqCst);
        }
        Ok(bytes)
    }
}
fn call(id: &str) -> ToolRoleCall {
    ToolRoleCall {
        session: "trap-cleanup".into(),
        turn: 1,
        call: id.into(),
        workspaces: vec!["main".into()],
        max_input_bytes: 1024,
        max_result_bytes: 1024,
        deadline_after: Some(Duration::from_secs(5)),
        name: "read_file".into(),
        input_json: r#"{"path":"note.txt"}"#.into(),
    }
}
struct TempRoot(PathBuf);
impl Drop for TempRoot {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn built_in_call_trap_releases_files_and_allows_same_engine_recovery() {
    let normal_artifact = support::required_component("trogonai-workspace-read-tool.wasm");
    let root = TempRoot(std::env::temp_dir().join(format!(
            "trogonai-trap-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
    std::fs::create_dir(&root.0).unwrap();
    std::fs::write(root.0.join("note.txt"), b"admitted payload").unwrap();
    std::fs::write(root.0.join("sibling.txt"), b"preserved").unwrap();
    let engine = crate::engine().unwrap();
    let fixture = load_tool_component(
        &engine,
        support::required_test_component("trogonai-tool-trap-fixture.wasm"),
    )
    .unwrap();
    let normal = load_tool_component(&engine, normal_artifact).unwrap();
    let counts = Arc::new(Counts::default());
    let mut state = ToolRoleState::new(WorkspaceFileLimits::default());
    state.files.admit("main", &root.0).unwrap();
    let inner = state.files.roots.remove("main").unwrap();
    state.files.roots.insert(
        "main".into(),
        Arc::new(ObservedDirectory {
            inner,
            counts: Arc::clone(&counts),
        }),
    );
    for (name, path, workspace) in [
        ("read_file", "note.txt", "foreign"),
        ("read_file", "../note.txt", "main"),
        ("wrong_tool", "note.txt", "main"),
    ] {
        let mut guard = ToolRoleState::new(WorkspaceFileLimits::default());
        guard.files.admit("main", &root.0).unwrap();
        let inner = guard.files.roots.remove("main").unwrap();
        guard.files.roots.insert(
            "main".into(),
            Arc::new(ObservedDirectory {
                inner,
                counts: Arc::clone(&counts),
            }),
        );
        let mut request = call("guard");
        request.name = name.into();
        request.input_json = serde_json::json!({"path": path}).to_string();
        request.workspaces = vec![workspace.into()];
        let rejected = describe_and_call(&engine, &fixture, guard, request).await.unwrap();
        assert!(rejected.outcome.is_err());
        assert_eq!(counts.opens.load(Ordering::SeqCst), 0);
    }
    let mut unrelated = ToolRoleState::new(WorkspaceFileLimits::default());
    unrelated.files.admit("main", &root.0).unwrap();
    let prior = unrelated.files.open("main", "sibling.txt").unwrap();
    let error = match describe_and_call(&engine, &fixture, state, call("trap")).await {
        Ok(_) => panic!("expected an ordinary in-call guest trap"),
        Err(error) => error,
    };
    assert_eq!(
        error.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::UnreachableCodeReached)
    );
    assert_eq!(counts.opens.load(Ordering::SeqCst), 1);
    assert_eq!(counts.reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        counts.drops.load(Ordering::SeqCst),
        1,
        "cleanup acknowledged while trap error remains alive"
    );
    assert!(unrelated.files.opened_metadata(&prior).is_ok());
    let denied = describe_and_call(
        &engine,
        &normal,
        ToolRoleState::new(WorkspaceFileLimits::default()),
        call("unadmitted"),
    )
    .await
    .unwrap();
    assert!(
        denied.outcome.is_err(),
        "trapped invocation must grant no authority to a fresh state"
    );
    let mut fresh = ToolRoleState::new(WorkspaceFileLimits::default());
    fresh.files.admit("main", &root.0).unwrap();
    let recovered = describe_and_call(&engine, &normal, fresh, call("recovery"))
        .await
        .unwrap();
    assert_eq!(
        recovered.outcome.as_ref().unwrap().content,
        "<path>note.txt</path>\n<content>\n1: admitted payload\n</content>"
    );
    assert_eq!(std::fs::read(root.0.join("note.txt")).unwrap(), b"admitted payload");
    assert_eq!(std::fs::read(root.0.join("sibling.txt")).unwrap(), b"preserved");
    assert_eq!(std::fs::read_dir(&root.0).unwrap().count(), 2);
    unrelated.files.drop_file(prior).unwrap();
    drop((recovered, unrelated, error));
}
