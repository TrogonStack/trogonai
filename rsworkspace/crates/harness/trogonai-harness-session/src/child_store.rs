//! The files a session keeps beside its log.
//!
//! A session's own record is the event log and the small markers around it.
//! Everything else a run leaves behind, the records of its background
//! processes, the output of its commands, what a browser tool captured, what a
//! subagent was told, lives in a tree of directories under the session's own,
//! and this is the only way in. A caller names a [`ManagedChildKind`] and a
//! [`ManagedName`]; where that lands on disk is not its business.
//!
//! The tree is opened lazily and one component at a time, because most runs
//! touch one branch of it and creating the rest would leave empty directories
//! behind for every session that ever started.

use crate::constants::MAX_NAME_BYTES;
pub use crate::constants::SUBAGENT_RELATIONSHIP_INDEX_FILE;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::private_state::{
    DurableError, LeafName, LockError, PrivateDirHandle, PrivateFileHandle, PrivateFileLock, PrivateStore, Stat,
};
use trogonai_harness_host::{CancelToken, Clock, FileKind, HostFailureError, Timer};

use crate::relationship_index;

/// One of the branches a session keeps beside its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManagedChildKind {
    /// What is known about each background process the session started.
    BackgroundRecords,
    /// What those background processes wrote.
    BackgroundLogs,
    /// What the session's commands left behind.
    CommandArtifacts,
    /// What a browser tool captured.
    BrowserArtifacts,
    /// Tool output too large to keep in the log.
    ToolResults,
    /// What the session's subagents are being told, and what they answered.
    SubagentControl,
    /// What a terminal the session opened is showing.
    TerminalState,
    /// What a terminal the session opened has been asked to prove.
    TerminalProofs,
    /// Display and prompt data an embedding client gave the session: its
    /// system prompt text and the MCP identity recorded for each tool name it
    /// called. Never a source of tool or filesystem permission authority.
    ClientContext,
    /// Accepted native inputs awaiting explicit or live execution.
    TurnQueue,
}

impl ManagedChildKind {
    /// Every branch, in the order this module lists them.
    pub const ALL: [Self; 10] = [
        Self::BackgroundRecords,
        Self::BackgroundLogs,
        Self::CommandArtifacts,
        Self::BrowserArtifacts,
        Self::ToolResults,
        Self::SubagentControl,
        Self::TerminalState,
        Self::TerminalProofs,
        Self::ClientContext,
        Self::TurnQueue,
    ];

    /// The word this branch is known by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BackgroundRecords => "background_records",
            Self::BackgroundLogs => "background_logs",
            Self::CommandArtifacts => "command_artifacts",
            Self::BrowserArtifacts => "browser_artifacts",
            Self::ToolResults => "tool_results",
            Self::SubagentControl => "subagent_control",
            Self::TerminalState => "terminal_state",
            Self::TerminalProofs => "terminal_proofs",
            Self::ClientContext => "client_context",
            Self::TurnQueue => "turn_queue",
        }
    }

    /// The directories between the session's own and this branch, outermost
    /// first.
    ///
    /// Two branches that share a prefix share the directory that prefix names,
    /// which is what lets the tree be opened one component at a time.
    #[must_use]
    pub const fn segments(self) -> &'static [&'static str] {
        match self {
            Self::BackgroundRecords => &["background"],
            Self::BackgroundLogs => &["background", "logs"],
            Self::CommandArtifacts => &["logs", "commands"],
            Self::BrowserArtifacts => &["artifacts", "browser"],
            Self::ToolResults => &["tool-results"],
            Self::SubagentControl => &["subagent"],
            Self::TerminalState => &["terminal", "state"],
            Self::TerminalProofs => &["terminal", "proofs"],
            Self::ClientContext => &["client-context"],
            Self::TurnQueue => &["turn-queue"],
        }
    }
}

impl fmt::Display for ManagedChildKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// What a hold on a session's managed children is allowed to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The hold may read what is there and may not make or change anything.
    ReadOnly,
    /// The hold may create, write, replace and remove.
    Writable,
}

impl Mode {
    /// Whether this hold may change what it is holding.
    #[must_use]
    pub const fn is_writable(self) -> bool {
        matches!(self, Self::Writable)
    }
}

/// Why a session's managed children could not be reached.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChildStoreError {
    /// The name is not one the runtime gives a managed child.
    #[error("`{0}` is not a name trogonai gives a managed child")]
    InvalidName(String),
    /// Something on the way is not the runtime's to follow.
    ///
    /// A symlink, or a name that is there but is not the kind of entry the
    /// branch is made of.
    #[error("a managed child of this session is not reachable by a path trogonai will follow")]
    PathUnsafe,
    /// The host cannot keep the branch to its owner.
    #[error("the host cannot keep this session's managed children to their owner")]
    PermissionsUnsupported,
    /// A hold that may only read was asked to write.
    #[error("this hold on the session's managed children may only read")]
    ReadOnly,
    /// A hold good for one branch was asked for another.
    #[error("this hold on the session's managed children only reaches {0}")]
    OutsideCapability(ManagedChildKind),
    /// A hold on what an older runtime left behind was asked for a branch it never
    /// kept.
    #[error("this hold reaches only what an older trogonai kept in this directory")]
    OutsideLegacyRoot,
    /// Nothing is filed under that name.
    #[error("the session has no such managed child")]
    NotFound,
    /// Something is filed under that name, and it is not the artifact that was written.
    #[error("the managed child is not the artifact that was written")]
    Corrupt,
    /// Something is already filed under that name.
    #[error("the session already has a managed child under that name")]
    AlreadyExists,
    /// The write landed or did not, and which cannot be told from here.
    #[error("a managed child of this session may or may not have been written")]
    CommitIndeterminate,
    /// Somebody else holds the entry, and still held it when the wait ran out.
    #[error("another process holds this managed child of the session")]
    LockBusy,
    /// This host cannot promise a caller is alone with an entry.
    #[error("this host cannot lock a managed child of the session")]
    LockUnsupported,
    /// The caller stopped waiting for the entry.
    #[error("the wait for this managed child of the session was called off")]
    LockCancelled,
    /// The host refused for some other reason.
    ///
    /// Keeping the host's own refusal costs nothing and is the difference between a full disk
    /// and a missing directory in a report.
    #[error("a managed child of this session could not be reached: {0}")]
    Host(HostFailureError),
}

impl ChildStoreError {
    /// The word a trace line uses for this refusal.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::InvalidName(_) => "InvalidManagedChildName",
            Self::PathUnsafe => "SessionPathUnsafe",
            Self::PermissionsUnsupported => "PrivateStatePermissionsUnsupported",
            Self::ReadOnly => "SessionChildReadOnly",
            Self::OutsideCapability(_) | Self::OutsideLegacyRoot => "SessionChildStoreFailed",
            Self::NotFound => "FileNotFound",
            Self::Corrupt => "ManagedChildCorrupt",
            Self::AlreadyExists => "PathAlreadyExists",
            Self::CommitIndeterminate => "SessionChildCommitIndeterminate",
            Self::LockBusy => "LockBusy",
            Self::LockUnsupported => "LockUnsupported",
            Self::LockCancelled => "SessionChildLockCancelled",
            Self::Host(_) => "SessionChildStoreFailed",
        }
    }
}

impl From<DurableError> for ChildStoreError {
    fn from(error: DurableError) -> Self {
        match error {
            DurableError::PathUnsafe => Self::PathUnsafe,
            DurableError::PermissionsUnsupported => Self::PermissionsUnsupported,
            DurableError::AccessDenied => Self::Host(HostFailureError::PermissionDenied),
            DurableError::NotWritten(failure) | DurableError::Host(failure) => Self::Host(failure),
            DurableError::Indeterminate(_) => Self::CommitIndeterminate,
        }
    }
}

impl From<LockError> for ChildStoreError {
    fn from(error: LockError) -> Self {
        match error {
            LockError::Busy => Self::LockBusy,
            LockError::Cancelled => Self::LockCancelled,
            LockError::Unsupported => Self::LockUnsupported,
            LockError::Unavailable(failure) => failure.into(),
        }
    }
}

impl From<HostFailureError> for ChildStoreError {
    fn from(failure: HostFailureError) -> Self {
        match failure {
            HostFailureError::Symlink | HostFailureError::WrongKind => Self::PathUnsafe,
            HostFailureError::PermissionsUnsupported => Self::PermissionsUnsupported,
            HostFailureError::NotFound => Self::NotFound,
            HostFailureError::AlreadyExists => Self::AlreadyExists,
            other => Self::Host(other),
        }
    }
}

/// The name of one entry in a branch of a session's managed children.
///
/// Narrower than the host's [`LeafName`], which only asks that a name name an
/// entry rather than a path. These names are written by the runtime, read back by the runtime,
/// and put in front of people in reports, so they are kept to the bytes that
/// mean the same thing on every filesystem the runtime runs on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ManagedName(LeafName);

impl ManagedName {
    /// The name, if it is one the runtime gives a managed child.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError::InvalidName`] for an empty name, for one
    /// longer than 255 bytes, for `.` and `..`, and for anything holding a byte
    /// outside ASCII letters, digits, `.`, `_` and `-`.
    pub fn new(name: impl Into<String>) -> Result<Self, ChildStoreError> {
        let name = name.into();
        if !is_managed_name(name.as_bytes()) {
            return Err(ChildStoreError::InvalidName(name));
        }
        LeafName::new(name)
            .map(Self)
            .map_err(|refused| ChildStoreError::InvalidName(refused.0))
    }

    /// A name fixed in the source, checked when the program is compiled.
    ///
    /// # Panics
    ///
    /// When `name` would be refused by [`Self::new`]; in a `const` this stops
    /// the build instead.
    #[must_use]
    pub const fn from_static(name: &'static str) -> Self {
        assert!(
            is_managed_name(name.as_bytes()),
            "a fixed managed name must be one the runtime gives a managed child"
        );
        Self(LeafName::from_static(name))
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// The name as the host asks for it.
    #[must_use]
    pub fn leaf(&self) -> LeafName {
        self.0.clone()
    }
}

/// Whether `name` is nonempty, at most 255 bytes, not `.` or `..`, and made
/// only of ASCII letters, digits, `.`, `_` and `-`.
const fn is_managed_name(name: &[u8]) -> bool {
    if name.is_empty() || name.len() > MAX_NAME_BYTES || matches!(name, b"." | b"..") {
        return false;
    }
    let mut index = 0;
    while index < name.len() {
        let byte = name[index];
        if !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')) {
            return false;
        }
        index += 1;
    }
    true
}

impl fmt::Display for ManagedName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_str())
    }
}

/// What is known about one file among a session's managed children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManagedStat {
    /// How many bytes it holds.
    pub size: u64,
    /// When it was last written, in nanoseconds either side of the epoch.
    pub modified_at_ns: i128,
}

/// One entry in a branch, named the two ways a caller needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedEntry {
    /// What the entry is called within its branch.
    pub relative_name: ManagedName,
    /// Where the entry is, for showing to somebody.
    ///
    /// `None` when the branch has no path worth showing, which is the case for
    /// a store that is not backed by a filesystem at all.
    pub display_path: Option<String>,
}

/// A file among a session's managed children, held open.
///
/// Here the handle is the value, and whoever holds it holds the file open.
pub struct ManagedFile {
    file: Box<dyn PrivateFileHandle>,
    relative_name: ManagedName,
    display_path: Option<String>,
    written_through: u64,
}

impl fmt::Debug for ManagedFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedFile")
            .field("relative_name", &self.relative_name)
            .field("display_path", &self.display_path)
            .finish_non_exhaustive()
    }
}

impl ManagedFile {
    /// A managed file over an already opened and already verified handle.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the host will not say how long the file
    /// already is.
    pub async fn open(
        file: Box<dyn PrivateFileHandle>,
        relative_name: ManagedName,
        display_path: Option<String>,
    ) -> Result<Self, ChildStoreError> {
        let written_through = file.stat().await?.size;
        Ok(Self {
            file,
            relative_name,
            display_path,
            written_through,
        })
    }

    /// What the file is called within its branch.
    #[must_use]
    pub const fn relative_name(&self) -> &ManagedName {
        &self.relative_name
    }

    /// Where the file is, for showing to somebody.
    #[must_use]
    pub fn display_path(&self) -> Option<&str> {
        self.display_path.as_deref()
    }

    /// The open file itself, for handing to something that must write into it.
    ///
    /// The host here has no descriptors, so what is handed out is the file it does have; a host
    /// that can start a process is the one that knows how to give it to a child. The managed
    /// file stays the owner and has to outlive whatever it was handed to.
    #[must_use]
    pub fn handle(&self) -> &dyn PrivateFileHandle {
        self.file.as_ref()
    }

    /// Writes `bytes` at the end of what the file already holds.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the host refuses the write.
    pub async fn write_all(&mut self, bytes: &[u8]) -> Result<(), ChildStoreError> {
        self.file.write_at(self.written_through, bytes).await?;
        self.written_through = self
            .written_through
            .saturating_add(bytes.len().try_into().unwrap_or(u64::MAX));
        Ok(())
    }

    /// Puts what has been written where a later run will find it.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the host cannot promise the bytes are
    /// down.
    pub async fn sync(&self) -> Result<(), ChildStoreError> {
        self.file.sync().await.map_err(Into::into)
    }

    /// Everything the file holds, up to `max_bytes`.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the file holds more than `max_bytes` or
    /// cannot be read.
    pub async fn read_to_end(&self, max_bytes: usize) -> Result<Vec<u8>, ChildStoreError> {
        self.file.read_all(max_bytes).await.map_err(Into::into)
    }

    /// At most `len` bytes starting at `start`.
    ///
    /// A range that runs past the end of the file answers with what was there,
    /// which is how a reader tailing a file that is still being written learns
    /// it has caught up.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the host refuses the read.
    pub async fn read_range(&self, start: u64, len: usize) -> Result<Vec<u8>, ChildStoreError> {
        if len == 0 {
            return Ok(Vec::new());
        }
        self.file.read_range(start, len).await.map_err(Into::into)
    }

    /// What is known about the file.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the file has stopped being private
    /// state under the runtime's sole ownership, or when the host refuses the question.
    pub async fn stat(&self) -> Result<ManagedStat, ChildStoreError> {
        managed_stat(self.file.stat().await?)
    }
}

/// What is known about a file that is still the runtime's alone to hold.
fn managed_stat(stat: Stat) -> Result<ManagedStat, ChildStoreError> {
    verify_private_stat(stat)?;
    Ok(ManagedStat {
        size: stat.size,
        modified_at_ns: stat.modified_ns,
    })
}

/// Refuses a file that is not a lone regular file only its owner can read.
fn verify_private_stat(stat: Stat) -> Result<(), ChildStoreError> {
    if !stat.is_lone_file() {
        return Err(ChildStoreError::PathUnsafe);
    }
    if !stat.is_private_file() {
        return Err(ChildStoreError::PermissionsUnsupported);
    }
    Ok(())
}

/// What a file is being opened for.
///
/// This is those two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileAccess {
    /// Opened to be read, and not to be changed in any way.
    Read,
    /// Opened to be written, by a hold that may write.
    Write,
}

/// Where each branch sits under the directory a hold was opened on.
///
/// A session the runtime writes now keeps every branch under the session's own
/// directory, each at its own place. A session written by an older runtime kept one
/// branch, or the background pair, where the session directory would be, so a
/// hold on one of those has nothing to walk down to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// Every branch, each under the session's own directory.
    Session,
    /// One branch, which is the directory the hold was opened on.
    LegacyBranch(ManagedChildKind),
    /// The records an older runtime wrote, and the logs it kept under them.
    LegacyBackground,
}

impl Layout {
    /// Where `kind` sits under a hold laid out this way, if it is there at all.
    fn segments(self, kind: ManagedChildKind) -> Option<&'static [&'static str]> {
        match self {
            Self::Session => Some(kind.segments()),
            Self::LegacyBranch(only) => (kind == only).then_some(&[]),
            Self::LegacyBackground => match kind {
                ManagedChildKind::BackgroundRecords => Some(&[]),
                ManagedChildKind::BackgroundLogs => Some(&["logs"]),
                _ => None,
            },
        }
    }

    /// What to say to a caller asking for a branch this layout does not have.
    const fn outside(self) -> ChildStoreError {
        match self {
            Self::LegacyBranch(only) => ChildStoreError::OutsideCapability(only),
            Self::Session | Self::LegacyBackground => ChildStoreError::OutsideLegacyRoot,
        }
    }
}

/// A way in to one session's managed children.
///
/// Holding one of these is what lets a caller reach the files beside a
/// session's log. It says nothing about the log itself: a subagent handed a
/// [`Mode::Writable`] hold restricted to [`ManagedChildKind::SubagentControl`]
/// may write there and nowhere else, and may not append a single event.
///
/// The branches are opened lazily, one directory at a time, and every directory
/// opened along the way is kept, so two branches that share a prefix open it
/// once between them.
pub struct SessionChildCapability {
    session_dir: Arc<dyn PrivateDirHandle>,
    display_session_path: String,
    mode: Mode,
    layout: Layout,
    allowed_kind: Option<ManagedChildKind>,
    opened: HashMap<String, Arc<dyn PrivateDirHandle>>,
    indeterminate: HashMap<ManagedChildKind, ManagedName>,
}

impl fmt::Debug for SessionChildCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionChildCapability")
            .field("display_session_path", &self.display_session_path)
            .field("mode", &self.mode)
            .field("allowed_kind", &self.allowed_kind)
            .finish_non_exhaustive()
    }
}

impl SessionChildCapability {
    /// A hold on everything one session keeps beside its log.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the session's own directory is not one
    /// The runtime will keep private state in.
    pub async fn init(
        session_dir: Arc<dyn PrivateDirHandle>,
        display_session_path: impl Into<String>,
        mode: Mode,
    ) -> Result<Self, ChildStoreError> {
        verify_private_dir(session_dir.stat().await?)?;
        Ok(Self {
            session_dir,
            display_session_path: display_session_path.into(),
            mode,
            layout: Layout::Session,
            allowed_kind: None,
            opened: HashMap::new(),
            indeterminate: HashMap::new(),
        })
    }

    /// A hold good only for what a session's subagents are being told.
    ///
    /// This is not authority over the session's transcript, and cannot become
    /// it: every other branch answers [`ChildStoreError::OutsideCapability`].
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the session's own directory is not one
    /// The runtime will keep private state in.
    pub async fn init_subagent_control(
        session_dir: Arc<dyn PrivateDirHandle>,
        display_session_path: impl Into<String>,
        mode: Mode,
    ) -> Result<Self, ChildStoreError> {
        Self::restricted(
            session_dir,
            display_session_path,
            mode,
            ManagedChildKind::SubagentControl,
        )
        .await
    }

    /// A hold good only for what a terminal the session opened is showing.
    ///
    /// Holder proofs are a different branch and stay out of reach.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the session's own directory is not one
    /// The runtime will keep private state in.
    pub async fn init_terminal_state(
        session_dir: Arc<dyn PrivateDirHandle>,
        display_session_path: impl Into<String>,
        mode: Mode,
    ) -> Result<Self, ChildStoreError> {
        Self::restricted(session_dir, display_session_path, mode, ManagedChildKind::TerminalState).await
    }

    /// A hold good only for what a terminal has been asked to prove.
    ///
    /// What the terminal is showing is a different branch and stays out of
    /// reach.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the session's own directory is not one
    /// The runtime will keep private state in.
    pub async fn init_terminal_proofs(
        session_dir: Arc<dyn PrivateDirHandle>,
        display_session_path: impl Into<String>,
        mode: Mode,
    ) -> Result<Self, ChildStoreError> {
        Self::restricted(
            session_dir,
            display_session_path,
            mode,
            ManagedChildKind::TerminalProofs,
        )
        .await
    }

    async fn restricted(
        session_dir: Arc<dyn PrivateDirHandle>,
        display_session_path: impl Into<String>,
        mode: Mode,
        kind: ManagedChildKind,
    ) -> Result<Self, ChildStoreError> {
        let mut capability = Self::init(session_dir, display_session_path, mode).await?;
        capability.allowed_kind = Some(kind);
        Ok(capability)
    }

    /// A hold on one branch an older runtime kept in a directory of its own.
    ///
    /// There is no session directory above it, so the branch is the directory
    /// the hold was opened on and nothing is walked down to. `route_path` is
    /// where that directory is, for a report to print.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the directory is not one the runtime will keep
    /// private state in, or when a writable hold cannot make it the runtime's alone.
    /// A second hold on the same session-wide tree, independent of the first.
    ///
    /// Opens nothing again: the directory was already verified when the first
    /// hold was taken, and a duplicate is only defined for the current layout.
    #[must_use]
    pub fn duplicate(&self) -> Self {
        Self {
            session_dir: Arc::clone(&self.session_dir),
            display_session_path: self.display_session_path.clone(),
            mode: self.mode,
            layout: Layout::Session,
            allowed_kind: None,
            opened: HashMap::new(),
            indeterminate: HashMap::new(),
        }
    }

    /// A hold on one branch an older runtime kept, when the directory is already open.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the directory is not one the runtime will keep
    /// private state in, or when a writable hold cannot make it the runtime's alone.
    pub async fn init_opened_legacy_route(
        route_dir: Arc<dyn PrivateDirHandle>,
        route_path: impl Into<String>,
        kind: ManagedChildKind,
        mode: Mode,
    ) -> Result<Self, ChildStoreError> {
        let capability = Self {
            session_dir: route_dir,
            display_session_path: route_path.into(),
            mode,
            layout: Layout::LegacyBranch(kind),
            allowed_kind: None,
            opened: HashMap::new(),
            indeterminate: HashMap::new(),
        };
        capability.claim_component(capability.session_dir.as_ref()).await?;
        Ok(capability)
    }

    /// Delegates existing writable authority over tool results alone.
    ///
    /// # Errors
    ///
    /// Refuses read-only, legacy, and differently restricted holds.
    pub fn tool_results_writer(&self) -> Result<Self, ChildStoreError> {
        self.require_writable()?;
        if self.layout != Layout::Session {
            return Err(ChildStoreError::OutsideLegacyRoot);
        }
        if let Some(allowed) = self.allowed_kind
            && allowed != ManagedChildKind::ToolResults
        {
            return Err(ChildStoreError::OutsideCapability(allowed));
        }
        Ok(Self {
            session_dir: Arc::clone(&self.session_dir),
            display_session_path: self.display_session_path.clone(),
            mode: Mode::Writable,
            layout: Layout::Session,
            allowed_kind: Some(ManagedChildKind::ToolResults),
            opened: HashMap::new(),
            indeterminate: self
                .indeterminate
                .iter()
                .filter(|(kind, _)| **kind == ManagedChildKind::ToolResults)
                .map(|(kind, name)| (*kind, name.clone()))
                .collect(),
        })
    }

    /// Opens one child route stored directly by an older runtime release.
    pub async fn init_legacy_route(
        route_dir: Arc<dyn PrivateDirHandle>,
        route_path: impl Into<String>,
        kind: ManagedChildKind,
        mode: Mode,
    ) -> Result<Self, ChildStoreError> {
        Self::init_opened_legacy_route(route_dir, route_path, kind, mode).await
    }

    /// A hold on the background records an older runtime kept in a directory of its
    /// own, and on the logs beside them.
    ///
    /// The logs sit one level down, under `logs`, and are opened the first time
    /// they are asked for, so a session that never ran a background command
    /// reads as a branch that is not there rather than as a failure.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the directory is not one the runtime will keep
    /// private state in, or when a writable hold cannot make it the runtime's alone.
    pub async fn init_legacy_background_routes(
        background_dir: Arc<dyn PrivateDirHandle>,
        background_path: impl Into<String>,
        mode: Mode,
    ) -> Result<Self, ChildStoreError> {
        let capability = Self {
            session_dir: background_dir,
            display_session_path: background_path.into(),
            mode,
            layout: Layout::LegacyBackground,
            allowed_kind: None,
            opened: HashMap::new(),
            indeterminate: HashMap::new(),
        };
        capability.claim_component(capability.session_dir.as_ref()).await?;
        Ok(capability)
    }

    /// What this hold is allowed to do.
    #[must_use]
    pub const fn mode(&self) -> Mode {
        self.mode
    }

    /// Where the session this hold belongs to sits, for showing to somebody.
    ///
    /// Spelled from the sessions directory of the store that opened the hold,
    /// so it says which store's session this is rather than where the handle
    /// happens to resolve to now.
    #[must_use]
    pub fn display_session_path(&self) -> &str {
        &self.display_session_path
    }

    /// The one branch this hold reaches, when it is good for only one.
    #[must_use]
    pub const fn allowed_kind(&self) -> Option<ManagedChildKind> {
        self.allowed_kind
    }

    /// Where a branch is, for showing to somebody.
    ///
    /// Not authoritative: it is what a report prints, not what anything opens.
    /// A hold on what an older runtime left behind, asked about a branch it does not
    /// reach, answers where that branch would sit under a session directory.
    #[must_use]
    pub fn display_route_path(&self, kind: ManagedChildKind) -> String {
        let segments = self.layout.segments(kind).unwrap_or_else(|| kind.segments());
        let mut path = self.display_session_path.clone();
        for segment in segments {
            path.push('/');
            path.push_str(segment);
        }
        path
    }

    /// Where one file in a branch is, for showing to somebody.
    #[must_use]
    pub fn display_path(&self, kind: ManagedChildKind, name: &ManagedName) -> String {
        format!("{}/{name}", self.display_route_path(kind))
    }

    /// One entry named the two ways a caller needs it.
    #[must_use]
    pub fn managed_entry(&self, kind: ManagedChildKind, name: ManagedName) -> ManagedEntry {
        let display_path = Some(self.display_path(kind, &name));
        ManagedEntry {
            relative_name: name,
            display_path,
        }
    }

    /// The directory a branch lives in, opening what is missing on the way.
    ///
    /// `None` means the branch is not there and this call was not asked to make
    /// it, which is what a reader of a session that never used the branch gets.
    async fn route(
        &mut self,
        kind: ManagedChildKind,
        create_if_missing: bool,
    ) -> Result<Option<Arc<dyn PrivateDirHandle>>, ChildStoreError> {
        if let Some(allowed) = self.allowed_kind
            && kind != allowed
        {
            return Err(ChildStoreError::OutsideCapability(allowed));
        }
        let Some(segments) = self.layout.segments(kind) else {
            return Err(self.layout.outside());
        };
        let mut parent = Arc::clone(&self.session_dir);
        let mut walked = String::new();
        for segment in segments {
            if !walked.is_empty() {
                walked.push('/');
            }
            walked.push_str(segment);
            if let Some(already) = self.opened.get(&walked) {
                parent = Arc::clone(already);
                continue;
            }
            let Some(opened) = self
                .ensure_component(parent.as_ref(), segment, create_if_missing)
                .await?
            else {
                return Ok(None);
            };
            self.opened.insert(walked.clone(), Arc::clone(&opened));
            parent = opened;
        }
        Ok(Some(parent))
    }

    /// The branch directory a write is about to land in.
    async fn writable_route(&mut self, kind: ManagedChildKind) -> Result<Arc<dyn PrivateDirHandle>, ChildStoreError> {
        // A route asked to create what is missing answers None only if it could not reach it.
        self.route(kind, true).await?.ok_or(ChildStoreError::PathUnsafe)
    }

    async fn ensure_component(
        &self,
        parent: &dyn PrivateDirHandle,
        name: &'static str,
        create_if_missing: bool,
    ) -> Result<Option<Arc<dyn PrivateDirHandle>>, ChildStoreError> {
        let leaf = crate::own_names::fixed_leaf(name);
        if let Some(dir) = parent.open_child_dir(&leaf).await? {
            self.claim_component(dir.as_ref()).await?;
            return Ok(Some(dir));
        }
        if !create_if_missing {
            return Ok(None);
        }
        if !self.mode.is_writable() {
            return Err(ChildStoreError::ReadOnly);
        }
        let opened = parent
            .open_or_create_child_dir(&leaf, trogonai_harness_host::Mode::PRIVATE_DIR)
            .await?;
        let created = opened.was_created();
        let dir = opened.into_handle();
        self.claim_component(dir.as_ref()).await?;
        if created {
            parent.sync().await?;
        }
        Ok(Some(dir))
    }

    /// Makes a branch directory the runtime's alone, and refuses it if it cannot be.
    async fn claim_component(&self, dir: &dyn PrivateDirHandle) -> Result<(), ChildStoreError> {
        if self.mode.is_writable() {
            dir.set_permissions(trogonai_harness_host::Mode::PRIVATE_DIR)
                .await
                .map_err(|_| ChildStoreError::PermissionsUnsupported)?;
        }
        verify_private_dir(dir.stat().await?)
    }

    /// Files a new entry in a branch, and refuses to touch one already there.
    ///
    /// The file is created, made the runtime's alone, and the branch it landed in is
    /// synced before the handle comes back, so a caller that writes and syncs
    /// through the handle knows the name will still be there afterwards.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError::AlreadyExists`] when something is already
    /// filed under that name, [`ChildStoreError::ReadOnly`] for a hold that may
    /// not write, and other [`ChildStoreError`]s when the branch cannot be
    /// reached or what is there is not the runtime's alone.
    pub async fn create_exclusive_file(
        &mut self,
        kind: ManagedChildKind,
        name: &ManagedName,
    ) -> Result<ManagedFile, ChildStoreError> {
        self.require_writable()?;
        self.resolve_indeterminate(kind).await?;
        let route = self.writable_route(kind).await?;
        let leaf = name.leaf();
        let opened = route
            .open_or_create_child_file(&leaf, trogonai_harness_host::Mode::PRIVATE_FILE)
            .await?;
        let created = opened.was_created();
        let file = opened.into_handle();
        if !created {
            verify_private_stat(file.stat().await?)?;
            return Err(ChildStoreError::AlreadyExists);
        }
        file.set_permissions(trogonai_harness_host::Mode::PRIVATE_FILE)
            .await
            .map_err(|_| ChildStoreError::PermissionsUnsupported)?;
        verify_private_stat(file.stat().await?)?;
        if let Err(failure) = route.sync().await {
            drop(file);
            let _ = route.remove_child(&leaf).await;
            return Err(failure.into());
        }
        ManagedFile::open(file, name.clone(), Some(self.display_path(kind, name))).await
    }

    /// Puts `bytes` under `name`, all of them or none of them.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError::CommitIndeterminate`] when the new bytes are
    /// in place but nothing can promise they survive a crash. The name is
    /// remembered, and the next write to the branch settles it.
    pub async fn atomic_replace(
        &mut self,
        kind: ManagedChildKind,
        name: &ManagedName,
        bytes: &[u8],
    ) -> Result<ManagedEntry, ChildStoreError> {
        self.require_writable()?;
        self.resolve_indeterminate(kind).await?;
        let route = self.writable_route(kind).await?;
        match PrivateStore::new(route).replace(&name.leaf(), bytes).await {
            Ok(()) => {
                self.indeterminate.remove(&kind);
                Ok(self.managed_entry(kind, name.clone()))
            }
            Err(DurableError::Indeterminate(_)) => {
                self.indeterminate.insert(kind, name.clone());
                Err(ChildStoreError::CommitIndeterminate)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Cuts a file in a branch back to `length`.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError::NotFound`] when the branch or the file is not
    /// there, [`ChildStoreError::ReadOnly`] for a hold that may not write, and
    /// other [`ChildStoreError`]s when the host refuses.
    pub async fn truncate(
        &mut self,
        kind: ManagedChildKind,
        name: &ManagedName,
        length: u64,
    ) -> Result<(), ChildStoreError> {
        self.require_writable()?;
        let Some(route) = self.route(kind, false).await? else {
            return Err(ChildStoreError::NotFound);
        };
        let mut file = open_private_file(route.as_ref(), name, FileAccess::Write).await?;
        file.set_length(length).await?;
        file.sync().await?;
        Ok(())
    }

    /// Unfiles an entry from a branch.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError::NotFound`] when the branch or the entry is
    /// not there, [`ChildStoreError::ReadOnly`] for a hold that may not write,
    /// and other [`ChildStoreError`]s when what is there is not the runtime's alone.
    pub async fn delete(&mut self, kind: ManagedChildKind, name: &ManagedName) -> Result<(), ChildStoreError> {
        self.require_writable()?;
        self.resolve_indeterminate(kind).await?;
        let Some(route) = self.route(kind, false).await? else {
            return Err(ChildStoreError::NotFound);
        };
        self.stat(kind, name).await?;
        route.remove_child(&name.leaf()).await?;
        route.sync().await?;
        Ok(())
    }

    /// Refiles an entry in a branch under another name.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError::AlreadyExists`] when the new name is taken,
    /// [`ChildStoreError::NotFound`] when the old one is not, and
    /// [`ChildStoreError::CommitIndeterminate`] when the entry moved but
    /// nothing can promise it stays moved.
    pub async fn rename(
        &mut self,
        kind: ManagedChildKind,
        source_name: &ManagedName,
        target_name: &ManagedName,
    ) -> Result<(), ChildStoreError> {
        self.require_writable()?;
        self.resolve_indeterminate(kind).await?;
        let Some(route) = self.route(kind, false).await? else {
            return Err(ChildStoreError::NotFound);
        };
        self.stat(kind, source_name).await?;
        match self.stat(kind, target_name).await {
            Ok(_) => return Err(ChildStoreError::AlreadyExists),
            Err(ChildStoreError::NotFound) => {}
            Err(error) => return Err(error),
        }
        route.rename_child(&source_name.leaf(), &target_name.leaf()).await?;
        self.indeterminate.insert(kind, target_name.clone());
        route.sync().await.map_err(|_| ChildStoreError::CommitIndeterminate)?;
        self.indeterminate.remove(&kind);
        Ok(())
    }

    /// Takes the entry in `kind` named `name` for this caller alone.
    ///
    /// The branch is made if it is not there, because a caller taking a lock is
    /// about to write. The lock is released when what comes back is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError::LockBusy`] when somebody else still held it
    /// when `within` ran out, [`ChildStoreError::LockUnsupported`] on a host
    /// that cannot promise this at all, and
    /// [`ChildStoreError::LockCancelled`] when the caller stopped waiting.
    pub async fn acquire_timed_advisory_lock(
        &mut self,
        kind: ManagedChildKind,
        name: &ManagedName,
        within: Duration,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<PrivateFileLock, ChildStoreError> {
        self.require_writable()?;
        let route = self.writable_route(kind).await?;
        let lock = PrivateStore::new(route)
            .lock(&name.leaf(), within, clock, timer, cancel)
            .await?;
        Ok(lock)
    }

    /// Whether `name` is the entry in `kind` whose write did not settle.
    #[must_use]
    pub fn has_indeterminate_entry(&self, kind: ManagedChildKind, name: &ManagedName) -> bool {
        self.indeterminate.get(&kind) == Some(name)
    }

    /// The entry in `kind` whose write did not settle, when one did not.
    #[must_use]
    pub fn indeterminate_entry_name(&self, kind: ManagedChildKind) -> Option<&ManagedName> {
        self.indeterminate.get(&kind)
    }

    /// Settles `name`, if it is the entry in `kind` whose write did not.
    ///
    /// `false` means there was nothing of that name to settle, which is what a
    /// caller checking on a write it is not sure about gets when the write
    /// landed cleanly.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError::ReadOnly`] for a hold that may not write, and
    /// [`ChildStoreError::CommitIndeterminate`] when it still cannot be told.
    pub async fn confirm_indeterminate_entry(
        &mut self,
        kind: ManagedChildKind,
        name: &ManagedName,
    ) -> Result<bool, ChildStoreError> {
        self.require_writable()?;
        if !self.has_indeterminate_entry(kind, name) {
            return Ok(false);
        }
        self.resolve_indeterminate(kind).await?;
        Ok(true)
    }

    /// Settles whatever write in `kind` did not settle, if one did not.
    async fn resolve_indeterminate(&mut self, kind: ManagedChildKind) -> Result<(), ChildStoreError> {
        let Some(name) = self.indeterminate.get(&kind).cloned() else {
            return Ok(());
        };
        let Some(route) = self.route(kind, false).await? else {
            return Err(ChildStoreError::NotFound);
        };
        drop(open_private_file(route.as_ref(), &name, FileAccess::Read).await?);
        route.sync().await.map_err(|_| ChildStoreError::CommitIndeterminate)?;
        self.indeterminate.remove(&kind);
        Ok(())
    }

    fn require_writable(&self) -> Result<(), ChildStoreError> {
        if self.mode.is_writable() {
            Ok(())
        } else {
            Err(ChildStoreError::ReadOnly)
        }
    }

    /// One file in a branch, held open for reading.
    ///
    /// # Errors
    ///
    /// Whether this session owns any subagent session at all.
    ///
    /// A header that counts its own occupied slots answers on its own. One
    /// written before the count was kept does not, and then the slots are read
    /// until the first occupied one turns up: the question is whether there is
    /// one, not how many there are, so nothing past it has to be read.
    ///
    /// A session with no relationship index owns nothing, which is not a
    /// failure: a session that never started a subagent never wrote one.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when the index is there but cannot be read,
    /// and [`ChildStoreError::Host`] wrapping what the index turned out not to
    /// be when it does not decode.
    pub async fn owns_any_subagent(&mut self) -> Result<bool, ChildStoreError> {
        let name = ManagedName::new(SUBAGENT_RELATIONSHIP_INDEX_FILE)?;
        let header = match self.open_file_read_only(ManagedChildKind::SubagentControl, &name).await {
            Ok(file) => {
                relationship_index::Header::decode(&file.read_to_end(relationship_index::MAX_HEADER_BYTES).await?)
                    .map_err(|_| ChildStoreError::PathUnsafe)?
            }
            Err(ChildStoreError::NotFound) => return Ok(false),
            Err(other) => return Err(other),
        };
        if let Some(active) = header.active_count {
            return Ok(active != 0);
        }

        let mut read = 0u64;
        let mut number = 0u64;
        while read < header.high_watermark {
            let page_name = ManagedName::new(relationship_index::page_file_name(number))?;
            let page = self
                .open_file_read_only(ManagedChildKind::SubagentControl, &page_name)
                .await?
                .read_to_end(relationship_index::MAX_PAGE_BYTES)
                .await?;
            let page = relationship_index::Page::decode(&page, number, header.storage_epoch)
                .map_err(|_| ChildStoreError::PathUnsafe)?;
            let slots = (header.high_watermark - read)
                .min(relationship_index::PAGE_SLOTS as u64)
                .try_into()
                .unwrap_or(relationship_index::PAGE_SLOTS);
            if page.slots[..slots]
                .iter()
                .any(|slot| matches!(slot, relationship_index::Slot::Occupied { .. }))
            {
                return Ok(true);
            }
            read += slots as u64;
            number += 1;
        }
        Ok(false)
    }

    /// Returns [`ChildStoreError::NotFound`] when the branch or the file is not
    /// there, and other [`ChildStoreError`]s when what is there is not the runtime's
    /// alone.
    pub async fn open_file_read_only(
        &mut self,
        kind: ManagedChildKind,
        name: &ManagedName,
    ) -> Result<ManagedFile, ChildStoreError> {
        let Some(route) = self.route(kind, false).await? else {
            return Err(ChildStoreError::NotFound);
        };
        let file = open_private_file(route.as_ref(), name, FileAccess::Read).await?;
        ManagedFile::open(file, name.clone(), Some(self.display_path(kind, name))).await
    }

    /// What is known about one file in a branch.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError::NotFound`] when the branch or the file is not
    /// there, and other [`ChildStoreError`]s when what is there is not the runtime's
    /// alone.
    pub async fn stat(&mut self, kind: ManagedChildKind, name: &ManagedName) -> Result<ManagedStat, ChildStoreError> {
        let Some(route) = self.route(kind, false).await? else {
            return Err(ChildStoreError::NotFound);
        };
        let file = open_private_file(route.as_ref(), name, FileAccess::Read).await?;
        managed_stat(file.stat().await?)
    }

    pub(crate) async fn stat_entry(
        &mut self,
        kind: ManagedChildKind,
        name: &ManagedName,
    ) -> Result<ManagedStat, ChildStoreError> {
        let Some(route) = self.route(kind, false).await? else {
            return Err(ChildStoreError::NotFound);
        };
        let stat = route.stat_child(&name.leaf()).await?.ok_or(ChildStoreError::NotFound)?;
        managed_stat(stat)
    }

    /// Everything filed in a branch.
    ///
    /// A branch that is not there holds nothing, which is not a failure: a
    /// session that never ran a command has no command artifacts.
    ///
    /// The order is the host's. A caller that needs one sorts.
    ///
    /// # Errors
    ///
    /// Returns [`ChildStoreError`] when something is filed there that runtime did
    /// not file, which is the one thing a caller must not read past.
    pub async fn iterate(&mut self, kind: ManagedChildKind) -> Result<Vec<ManagedName>, ChildStoreError> {
        let Some(route) = self.route(kind, false).await? else {
            return Ok(Vec::new());
        };
        let mut names = Vec::new();
        for leaf in route.children().await? {
            let name = ManagedName::new(leaf.as_str())?;
            if kind == ManagedChildKind::BackgroundRecords && name.as_str() == "logs" {
                let Some(nested) = route.open_child_dir(&leaf).await? else {
                    continue;
                };
                verify_private_dir(nested.stat().await?)?;
                continue;
            }
            let Some(stat) = route.stat_child(&leaf).await? else {
                return Err(ChildStoreError::NotFound);
            };
            verify_private_stat(stat)?;
            names.push(name);
        }
        Ok(names)
    }
}

/// Refuses a directory that is not one the runtime keeps private state in.
fn verify_private_dir(stat: Stat) -> Result<(), ChildStoreError> {
    if !matches!(stat.kind, FileKind::Directory) {
        return Err(ChildStoreError::PathUnsafe);
    }
    if !stat.is_private_dir() {
        return Err(ChildStoreError::PermissionsUnsupported);
    }
    Ok(())
}

/// One file in a branch, held open and checked to be the runtime's alone.
async fn open_private_file(
    dir: &dyn PrivateDirHandle,
    name: &ManagedName,
    access: FileAccess,
) -> Result<Box<dyn PrivateFileHandle>, ChildStoreError> {
    let leaf = name.leaf();
    let opened = match access {
        FileAccess::Read => dir.open_child_file(&leaf).await?,
        FileAccess::Write => dir.open_existing_child_file(&leaf).await?,
    };
    let Some(file) = opened else {
        return Err(ChildStoreError::NotFound);
    };
    if matches!(access, FileAccess::Write) {
        file.set_permissions(trogonai_harness_host::Mode::PRIVATE_FILE)
            .await
            .map_err(|_| ChildStoreError::PermissionsUnsupported)?;
    }
    verify_private_stat(file.stat().await?)?;
    Ok(file)
}

#[cfg(test)]
#[path = "child_store_tests.rs"]
mod tests;
