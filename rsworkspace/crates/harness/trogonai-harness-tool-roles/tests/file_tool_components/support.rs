//! One call to a real file-tool component through the real dispatcher.
//!
//! The component reads a `MemoryFileSystem` through a directory tree a test
//! can wrap, so a read can fail, wait forever or cancel the call at the exact
//! point a claim is about, which a real disk cannot be made to do on demand
//! (a root runner reads a mode-000 file).

use std::any::Any;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::{AdmittedToolInvocation, AllowAll, PermissionGate, PermissionMode, Tool, ToolContext};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::private_state::{DurableError, LockError, PrivateFileLock};
use trogonai_harness_host::{
    CancelToken, Child, ChildEntry, Directory, DirectoryBatch, DirectoryChildrenBatch, DirectoryEntryLimit,
    DirectoryTree, EntryState, FilePermissions, FileReadLimit, FileSystem, FinalSymlinkPolicy, FsError,
    HandlePathUnavailableError, Metadata, OpenedRegularFile, StagedFile,
};
use trogonai_harness_tool_roles::test_components::register_file_tools;
use trogonai_harness_tooling::{DispatchOutcome, Dispatcher, OutputLimit, Registry};
use trogonai_harness_types::{FileIdentity, SessionId, ToolCall, ToolCallId, ToolName, TurnId};

/// The tool `registry` serves as `name`; panics when it serves none.
pub fn tool<'r>(registry: &'r Registry, name: &str) -> &'r Arc<dyn Tool> {
    registry
        .get(&ToolName::new(name).expect("a tool name"))
        .unwrap_or_else(|| panic!("{name} is served"))
}

/// The workspace every fixture admits.
pub const WORKSPACE: &str = "/w";

/// What a test does at a read the component asks the host for. Each default
/// is the plain read.
#[async_trait]
pub trait ReadHook: Send + Sync {
    /// Opening the tree's root, which every search starts from.
    async fn root(&self) -> Result<(), FsError> {
        Ok(())
    }

    /// A window of an opened file, named by `path`.
    async fn range(
        &self,
        file: &dyn OpenedRegularFile,
        _path: &Path,
        offset: u64,
        limit: usize,
    ) -> Result<Vec<u8>, FsError> {
        file.read_range(offset, limit).await
    }

    /// The first `limit` bytes of an opened file, named by `path`.
    async fn prefix(&self, file: &dyn OpenedRegularFile, _path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        file.read_prefix(limit).await
    }

    /// A directory listing a search's walk asks for, by `path`.
    async fn listing(&self, _path: &Path) -> Result<(), FsError> {
        Ok(())
    }
}

/// A workspace at [`WORKSPACE`] and the call's permission setting.
pub struct Fixture {
    /// The files, as the host and the test both see them.
    pub files: MemoryFileSystem,
    /// The call's cancellation, which a hook may trip.
    pub cancel: CancelToken,
    hook: Option<Arc<dyn ReadHook>>,
    gate: Arc<dyn PermissionGate>,
    mode: PermissionMode,
    max_result_bytes: usize,
}

impl Fixture {
    /// `files` under an allow-all gate in Yolo mode.
    pub fn new(files: MemoryFileSystem) -> Self {
        Self {
            files: files.with_directory(WORKSPACE),
            cancel: CancelToken::new(),
            hook: None,
            gate: Arc::new(AllowAll),
            mode: PermissionMode::Yolo,
            max_result_bytes: OutputLimit::DEFAULT.max_bytes,
        }
    }

    /// Reads pass through `hook`.
    pub fn observed(mut self, hook: Arc<dyn ReadHook>) -> Self {
        self.hook = Some(hook);
        self
    }

    /// Calls are decided by `gate` in `mode`.
    pub fn gated(mut self, gate: Arc<dyn PermissionGate>, mode: PermissionMode) -> Self {
        self.gate = gate;
        self.mode = mode;
        self
    }

    /// Calls run with this cancellation, so a hook can trip it.
    pub fn cancelled_by(mut self, cancel: CancelToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// The registry serving `tool`.
    pub fn registry(&self, tool: &str) -> Registry {
        self.registry_of(&[tool])
    }

    /// One registry serving every tool in `tools`.
    ///
    /// # Panics
    ///
    /// When the components are not built: a claim nothing checked must not pass.
    pub fn registry_of(&self, tools: &[&str]) -> Registry {
        let files = Arc::new(self.files.clone());
        let (tree, files): (Arc<dyn DirectoryTree>, Arc<dyn FileSystem>) = match &self.hook {
            Some(hook) => (
                Arc::new(ObservedTree {
                    tree: files.clone(),
                    hook: Arc::clone(hook),
                }),
                Arc::new(ObservedFiles {
                    files,
                    hook: Arc::clone(hook),
                }),
            ),
            None => (files.clone(), files),
        };
        let mut registry = Registry::new();
        assert!(
            register_file_tools(&mut registry, tools, Path::new(WORKSPACE), tree, files),
            "the file tools are components; run mise run harness:components"
        );
        registry
    }

    /// The context a call runs under.
    pub fn context(&self) -> ToolContext {
        ToolContext {
            host: memory_host(self.files.clone()),
            session_id: SessionId::new("file-tool-claims").expect("id"),
            call_id: ToolCallId::new("claim-call").expect("id"),
            mode: self.mode,
            workspace_roots: vec![PathBuf::from(WORKSPACE)],
            home: None,
            tool_result_store: None,
            cancel: self.cancel.clone(),
            trace_parent: None,
        }
    }

    /// Runs one call of `tool` with `arguments`, admitted as the production
    /// turn admits it.
    pub fn run(&self, tool: &str, arguments: serde_json::Value) -> DispatchOutcome {
        let registry = self.registry(tool);
        let dispatcher = Dispatcher::new(registry, Arc::clone(&self.gate));
        self.dispatch(&dispatcher, tool, arguments)
    }

    /// Runs one call through `dispatcher`.
    pub fn dispatch(&self, dispatcher: &Dispatcher, tool: &str, arguments: serde_json::Value) -> DispatchOutcome {
        let context = self.context();
        let call = ToolCall::local(
            context.call_id.clone(),
            ToolName::new(tool).expect("tool"),
            arguments.to_string(),
        );
        let invocation = self.invocation(&call);
        block_on(dispatcher.dispatch_with_invocation(&call, &context, Some(invocation)))
    }

    /// The admission the production turn gives `call`.
    pub fn invocation(&self, call: &ToolCall) -> AdmittedToolInvocation {
        AdmittedToolInvocation {
            turn_id: TurnId::new(1),
            input_bytes: NonZeroU64::new(call.arguments_json.len() as u64).expect("input"),
            max_result_bytes: NonZeroU64::new(self.max_result_bytes as u64).expect("limit"),
            deadline: None,
        }
    }
}

/// Marks a guard's drop, which is how a test sees a pending read abandoned.
pub struct DropFlag(pub Arc<std::sync::atomic::AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The files a search walks by path, each directory listing passed through
/// the hook.
struct ObservedFiles {
    files: Arc<MemoryFileSystem>,
    hook: Arc<dyn ReadHook>,
}

#[async_trait]
impl FileSystem for ObservedFiles {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.files.read(path).await
    }
    async fn read_prefix_bounded(&self, path: &Path, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.files.read_prefix_bounded(path, limit).await
    }
    async fn read_range_bounded(&self, path: &Path, offset: u64, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.files.read_range_bounded(path, offset, limit).await
    }
    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        self.files.write(path, contents).await
    }
    async fn lock_private_file_mutation(
        &self,
        path: &Path,
        within: std::time::Duration,
    ) -> Result<PrivateFileLock, LockError> {
        self.files.lock_private_file_mutation(path, within).await
    }
    async fn validate_private_file_mutation(&self, path: &Path) -> Result<(), DurableError> {
        self.files.validate_private_file_mutation(path).await
    }
    async fn replace_private_file(&self, path: &Path, contents: &[u8]) -> Result<(), DurableError> {
        self.files.replace_private_file(path, contents).await
    }
    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        self.files.metadata(path).await
    }
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.hook.listing(path).await?;
        self.files.read_dir(path).await
    }
    async fn read_dir_bounded(&self, path: &Path, limit: DirectoryEntryLimit) -> Result<DirectoryBatch, FsError> {
        self.hook.listing(path).await?;
        self.files.read_dir_bounded(path, limit).await
    }
    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        self.files.remove(path).await
    }
    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        self.files.remove_dir(path).await
    }
    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        self.files.create_dir_all(path).await
    }
    async fn copy_permissions(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        self.files.copy_permissions(from, to).await
    }
    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        self.files.rename(from, to).await
    }
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.files.canonicalize(path).await
    }
    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.files.read_link(path).await
    }
    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.files.entry_identity(path).await
    }
}

struct ObservedTree {
    tree: Arc<dyn DirectoryTree>,
    hook: Arc<dyn ReadHook>,
}

#[async_trait]
impl DirectoryTree for ObservedTree {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        self.hook.root().await?;
        Ok(Box::new(ObservedDirectory {
            directory: self.tree.root().await?,
            hook: Arc::clone(&self.hook),
        }))
    }
}

struct ObservedDirectory {
    directory: Box<dyn Directory>,
    hook: Arc<dyn ReadHook>,
}

impl ObservedDirectory {
    fn wrap(&self, directory: Box<dyn Directory>) -> Box<dyn Directory> {
        Box::new(Self {
            directory,
            hook: Arc::clone(&self.hook),
        })
    }
}

#[async_trait]
impl Directory for ObservedDirectory {
    fn as_any(&self) -> &dyn Any {
        self
    }
    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(self.wrap(self.directory.duplicate().await?))
    }
    async fn open_child(&self, name: &str) -> Result<Child, FsError> {
        Ok(match self.directory.open_child(name).await? {
            Child::Directory(directory) => Child::Directory(self.wrap(directory)),
            other => other,
        })
    }
    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError> {
        self.directory.child_identity(name).await
    }
    async fn read_child_link(&self, name: &str) -> Result<PathBuf, FsError> {
        self.directory.read_child_link(name).await
    }
    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        self.directory.children().await
    }
    async fn children_bounded(&self, limit: DirectoryEntryLimit) -> Result<DirectoryChildrenBatch, FsError> {
        self.directory.children_bounded(limit).await
    }
    async fn read_child_prefix(&self, name: &str, limit: usize) -> Result<Vec<u8>, FsError> {
        self.directory.read_child_prefix(name, limit).await
    }
    async fn open_read_only_regular(
        &self,
        path: &Path,
        policy: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        let file = self.directory.open_read_only_regular(path, policy).await?;
        let path = file.path_evidence().await.map_err(|_| FsError::Unsupported)?;
        Ok(Box::new(ObservedFile {
            file,
            path,
            hook: Arc::clone(&self.hook),
        }))
    }
    async fn identity(&self) -> Result<FileIdentity, FsError> {
        self.directory.identity().await
    }
    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        self.directory.child_state(name).await
    }
    async fn create_child_dir(&self, name: &str) -> Result<(), FsError> {
        self.directory.create_child_dir(name).await
    }
    async fn remove_child_dir(&self, name: &str) -> Result<(), FsError> {
        self.directory.remove_child_dir(name).await
    }
    async fn remove_child_file(&self, name: &str) -> Result<(), FsError> {
        self.directory.remove_child_file(name).await
    }
    async fn create_child_file(
        &self,
        name: &str,
        permissions: FilePermissions,
    ) -> Result<Box<dyn StagedFile>, FsError> {
        self.directory.create_child_file(name, permissions).await
    }
    async fn rename_child(&self, from: &str, to: &str) -> Result<(), FsError> {
        self.directory.rename_child(from, to).await
    }
    async fn rename_child_to(
        &self,
        from: &str,
        destination: &dyn Directory,
        to: &str,
        replace: bool,
    ) -> Result<(), FsError> {
        // The inner tree only knows its own handles.
        let destination = destination
            .as_any()
            .downcast_ref::<Self>()
            .map_or(destination, |wrapped| wrapped.directory.as_ref());
        self.directory.rename_child_to(from, destination, to, replace).await
    }
}

struct ObservedFile {
    file: Box<dyn OpenedRegularFile>,
    path: PathBuf,
    hook: Arc<dyn ReadHook>,
}

#[async_trait]
impl OpenedRegularFile for ObservedFile {
    async fn metadata(&self) -> Result<Metadata, FsError> {
        self.file.metadata().await
    }
    async fn state(&self) -> Result<EntryState, FsError> {
        self.file.state().await
    }
    async fn path_evidence(&self) -> Result<PathBuf, HandlePathUnavailableError> {
        self.file.path_evidence().await
    }
    async fn read_range(&self, offset: u64, limit: usize) -> Result<Vec<u8>, FsError> {
        self.hook.range(self.file.as_ref(), &self.path, offset, limit).await
    }
    async fn read_prefix(&self, limit: usize) -> Result<Vec<u8>, FsError> {
        self.hook.prefix(self.file.as_ref(), &self.path, limit).await
    }
}

/// `files` as a git repository at [`WORKSPACE`] tracking `tracked`, so the
/// repository-aware walk is the one that runs.
pub fn repository(files: MemoryFileSystem, tracked: &[&str]) -> MemoryFileSystem {
    files
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_file(
            "/w/.git/config",
            "[core]\nrepositoryformatversion = 1\n[extensions]\nobjectformat = sha256\n",
        )
        .with_directory("/w/.git/objects")
        .with_directory("/w/.git/refs")
        .with_bytes("/w/.git/index", index(tracked))
}

/// A version 2 index naming `paths`, checksummed as a sha256 repository's is.
fn index(paths: &[&str]) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend_from_slice(&2_u32.to_be_bytes());
    bytes.extend_from_slice(&u32::try_from(paths.len()).expect("count").to_be_bytes());
    for path in paths {
        let start = bytes.len();
        bytes.extend_from_slice(&[0; 24]);
        bytes.extend_from_slice(&0o100_644_u32.to_be_bytes());
        bytes.extend_from_slice(&[0; 44]);
        bytes.extend_from_slice(&u16::try_from(path.len()).expect("length").to_be_bytes());
        bytes.extend_from_slice(path.as_bytes());
        bytes.push(0);
        while !(bytes.len() - start).is_multiple_of(8) {
            bytes.push(0);
        }
    }
    let digest = trogonai_harness_types::ContentHash::of(&bytes);
    bytes.extend_from_slice(digest.as_bytes());
    bytes
}
