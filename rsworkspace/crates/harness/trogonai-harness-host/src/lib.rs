//! Host capabilities the harness core depends on, expressed as traits.

#![forbid(unsafe_code)]

pub mod abnormal_exit;
pub mod agent_identity;
pub mod attached_process;
pub mod background_process;
pub mod cancel;
pub mod claim_guard;
pub mod clipboard;
pub mod clipboard_program;
pub mod clock;
pub mod current_process;
pub mod directory;
mod search_read;
pub use search_read::{SearchFileAccess, SearchFileRead, SearchReadError};
pub mod contract_approver;
pub mod contract_checker;
mod directory_batch;
mod directory_children_batch;
pub mod entropy;
pub mod env;
pub mod executable;
pub mod execution;
pub mod file_descriptor_limit;
pub mod file_read_limit;
pub mod foreground_child;
pub mod foreground_session;
pub mod fs;
pub mod handoff;
pub mod host_launch;
pub mod http;
pub mod http_pool;
pub mod http_redirect;
pub mod job_control;
pub mod journal;
pub mod js_host_clipboard;
pub mod js_host_tools;
pub mod language_services;
pub mod line_socket;
pub mod loopback;
#[cfg(feature = "memory")]
pub mod memory;
#[cfg(feature = "memory")]
mod memory_journal;
#[cfg(feature = "memory")]
mod memory_script;
pub mod private_file;
pub mod private_listener;
pub mod private_root;
pub mod private_state;
pub mod process;
pub mod process_lineage;
pub mod profile;
pub mod scope_lifecycle;
pub mod script_sandbox;
pub mod secrets;
pub mod selected_profile;
pub mod self_exe;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod workspace_directories;
pub mod workspace_root_files;
pub use selected_profile::{InvalidProfileRoot, selected_profile};
pub mod sign_in_storage;
pub mod sound;
pub mod standard_input;
pub mod standard_output;
pub mod terminal;
pub mod terminal_echo;
pub mod terminal_input;
pub mod terminal_mode;
pub mod terminal_output;
pub mod terminal_probe;
pub mod terminal_resize;
pub mod terminal_session;
pub mod terminal_window;
pub mod tmux_reset;
pub mod trace;
pub mod url_launcher;

use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use abnormal_exit::{
    AbnormalExitError, AbnormalExitHandlers, NoAbnormalExitHandlers, supports_terminal_job_control,
};
pub use agent_identity::AgentIdentity;
pub use attached_process::{
    Attached, AttachedProcess, ChildDiagnostics, ChildOutput, NoAttachedProcesses, ProcessAttach, STDERR_HEAD_CAPACITY,
    STDERR_TAIL_CAPACITY, StderrCapture,
};
pub use cancel::CancelToken;
pub use clipboard::{Clipboard, ClipboardError, NoClipboard};
pub use clipboard_program::{FILE_COPY_DEADLINE, ProgramClipboard};
pub use clock::{Clock, Timer, today_utc};
#[cfg(feature = "memory")]
pub use contract_approver::ScriptedContractApprover;
pub use contract_approver::{ApprovalDecision, ContractApprover};
#[cfg(feature = "memory")]
pub use contract_checker::ScriptedContractChecker;
pub use contract_checker::{CheckerError, ContractChecker};
pub use current_process::{CurrentProcess, CurrentProcessError, NoCurrentProcess, UserId};
pub use directory::{
    Child, ChildEntry, Directory, DirectoryTree, EntryState, FilePermissions, FinalSymlinkPolicy,
    HandlePathUnavailable, OpenedRegularFile, StagedFile,
};
pub use directory_batch::{DirectoryBatch, DirectoryCoverage, DirectoryEntryLimit};
pub use directory_children_batch::DirectoryChildrenBatch;
pub use entropy::Entropy;
pub use env::{Environment, HomeDirectory, MapEnvironment, NoEnvironment, home_directory, profile_home, shell_path};
pub use executable::{ExecutablePathError, RunningExecutable, without_deleted_marker};
pub use execution::{ExecutionBackend, ExecutionError, ExecutionOutcome, ExecutionRequest};
pub use file_descriptor_limit::{
    FileDescriptorBudget, FileDescriptorLimit, FileDescriptorLimitError, NoFileDescriptorLimit,
};
pub use file_read_limit::FileReadLimit;
pub use foreground_child::{
    ForegroundChild, ForegroundChildError, ForegroundChildren, ForegroundRace, ForegroundTerm, NoForegroundChildren,
};
pub use foreground_session::{
    ForegroundSessions, ForegroundSupervisor, READY_BYTE, RELEASE_BYTE, ReadySignal, SessionPhase, SupervisedTarget,
    SupervisorError, SupervisorExit, SupervisorHandle, TargetStart, TerminationWatch,
};
pub use fs::{FileSystem, FsError, Metadata, NoFileSystem};
pub use host_launch::{HostLaunchError, HostLauncher, NoHostLauncher};
pub use http::{HttpError, HttpRequest, HttpResponse, HttpTransport, Method, Redirects, ResponseBody};
pub use http_pool::GatewayHttpPool;
pub use job_control::{JobControl, JobControlError};
pub use js_host_clipboard::{ClipboardHost, JsHostClipboard};
pub use js_host_tools::{
    BRIDGE_MAX_RESULT_BYTES, HostToolCallCancelled, HostToolCallOutcome, JsHostTools, MAX_ENCODED_IMAGE_BYTES,
    MAX_RESULT_FRAME_BYTES, MAX_TOOL_IMAGES, ToolsHost,
};
pub use language_services::{
    Diagnostic, DiagnosticsReport, DiagnosticsRequest, DiagnosticsView, FileChange, FileDiagnostics, LanguageServices,
    Location, Navigation, NavigationRequest, Position, Query, Severity, Symbol, Unavailable,
};
pub use line_socket::{LineSocket, LineSocketError, MAX_LINE_BYTES, NoLineSocket, admissible_line};
pub use loopback::{Loopback, LoopbackError, LoopbackOpener, NoLoopback};
pub use private_file::{NoPrivateFiles, PrivateFileError, PrivateFiles};
pub use private_listener::{
    NoPrivateListeners, PeerOwner, PrivateConnection, PrivateListener, PrivateListenerError, PrivateListeners, Received,
};
pub use private_root::{NoPrivateRoots, PrivateRoots, PrivateStateError};
pub use private_state::{
    DurableError, FileKind, HostFailure, LeafName, LockError, Mode, Opened, PrivateDirHandle, PrivateFileHandle,
    PrivateFileLock, PrivateStore, Stat, UnsafeLeafName,
};
pub use process::{
    Command, ExitStatus, OutputCompleteness, ParentEnvironment, Pipeline, PipelineEvent, PipelineEvents, PipelineSpawn,
    PipelineStream, ProcessError, ProcessOutput, ProcessSpawn, TERMINATION_GRACE, TERMINATION_SETTLE_TIMEOUT,
    TerminationSource, reconcile_foreground_termination_source, termination_settle_expired,
};
pub use process_lineage::{
    CompletionStanding, LineageError, NoProcessLineage, ProcessEntry, ProcessGroupId, ProcessGroupState, ProcessId,
    ProcessIdentity, ProcessLineage, SessionId, SessionState, Signal, SignalError, process_is_alive,
};
pub use profile::{Capability, RuntimeProfile};
pub use script_sandbox::{
    DeferrableRun, Deferred, PausedRun, PendingRequest, ScriptConsole, ScriptInputs, ScriptLimits, ScriptRequest,
    ScriptSandbox, ScriptStartError, ScriptStep, ScriptStop, SearchDetail, ToolAnswer, ToolRequest, ToolSearch,
    WaitingOn, WaitingRun, ZeroLimit,
};
pub use secrets::{
    LaunchOutcome, NoSecretStore, NoUrlOpener, SecretError, SecretStore, SecretStorePresence, UrlOpener,
};
pub use self_exe::{
    LINUX_SELF_EXE, TEST_PRODUCT_EXE_VAR, path_for_peer_reexec, path_for_reexec, test_product_exe_from,
};
pub use sign_in_storage::{
    KEYCHAIN_DISABLE_VARIABLE, MAX_OAUTH_SESSION_BYTES, OAUTH_SESSION_SERVICE_NAME, SignInStorageBackend,
    SignInStorageUnavailable, combine_sign_in_presence, keychain_disabled, select_sign_in_storage_backend,
    sign_in_destination_available, sign_in_storage_backend,
};
pub use sound::{NoSoundPlayer, SoundError, SoundPlayer};
pub use standard_input::{NoStandardInput, StandardInput, StandardInputError};
pub use terminal::{NoTerminalTitle, TerminalTitle};
pub use terminal_session::{
    NoTerminalSessions, TerminalEvent, TerminalEvents, TerminalHandle, TerminalLaunch, TerminalLifecycle,
    TerminalSessionError, TerminalSessions, TerminalSignal, TerminalSize, TerminalStartupFailure,
};
pub use trace::{TraceContext, TraceOptions, TraceSink, Tracer};
pub use url_launcher::LauncherUrlOpener;

/// Whether the host can back an interactive terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalSupport {
    /// No PTY available.
    Unsupported,
    /// PTY-backed terminal sessions are available.
    Supported,
}

impl TerminalSupport {
    /// Whether terminal-backed tools may be advertised.
    #[must_use]
    pub fn is_supported(self) -> bool {
        matches!(self, Self::Supported)
    }

    /// What an operating system offers, before anything else is known about the
    /// build.
    #[must_use]
    pub const fn for_operating_system(os: OperatingSystem) -> Self {
        match os {
            OperatingSystem::MacOs | OperatingSystem::Linux => Self::Supported,
            OperatingSystem::Windows | OperatingSystem::Wasi | OperatingSystem::Other => Self::Unsupported,
        }
    }
}

/// An operating system, named only as far as capabilities depend on it.
///
/// Mirrors the `std.Target.Os.Tag` cases `nativeForOs` actually branches on. The
/// reference asks an exhaustive tag; only these five change an answer, and a
/// sixth case here would be a case nothing reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatingSystem {
    /// macOS.
    MacOs,
    /// Linux.
    Linux,
    /// Windows.
    Windows,
    /// WASI.
    Wasi,
    /// Another Unix, or a freestanding build with no operating system at all.
    Other,
}

impl OperatingSystem {
    /// The platform's own name for itself, as far as a portable build knows it.
    ///
    /// This is what [`Host::operating_system_text`] falls back to. A host that
    /// can ask the platform for its release replaces it with something more
    /// specific.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Linux => "linux",
            Self::Windows => "windows",
            Self::Wasi => "wasi",
            Self::Other => "unknown",
        }
    }
}

/// What a build runs on.
///
/// The distinction is not the instruction set but whether a sandbox stands
/// between the build and the operating system's syscalls. A WebAssembly build
/// still knows which OS is underneath, and still reports it, but may not ask it
/// for anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Compiled against the operating system directly.
    Native(OperatingSystem),
    /// Compiled to WebAssembly, hosted on this operating system.
    Wasm(OperatingSystem),
}

impl Target {
    /// The target this binary was built for.
    #[must_use]
    pub const fn current() -> Self {
        let os = if cfg!(target_os = "macos") {
            OperatingSystem::MacOs
        } else if cfg!(target_os = "linux") {
            OperatingSystem::Linux
        } else if cfg!(target_os = "windows") {
            OperatingSystem::Windows
        } else if cfg!(target_os = "wasi") {
            OperatingSystem::Wasi
        } else {
            OperatingSystem::Other
        };
        if cfg!(target_family = "wasm") {
            Self::Wasm(os)
        } else {
            Self::Native(os)
        }
    }

    /// The operating system underneath, sandbox or no sandbox.
    #[must_use]
    pub const fn operating_system(self) -> OperatingSystem {
        match self {
            Self::Native(os) | Self::Wasm(os) => os,
        }
    }
}

/// What the surrounding host permits.
///
/// Mirrors `host.Capabilities`. The core reads this to decide which tools to
/// advertise, rather than probing the platform directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// An OS sandbox can confine spawned commands.
    pub os_sandbox: bool,
    /// Long-lived background processes may be spawned.
    pub background_processes: bool,
    /// URLs can be opened somehow.
    pub url_open: bool,
    /// The platform opens URLs itself, rather than through a helper the host
    /// supplies.
    ///
    /// Read by the login flow, which offers to open a browser only where doing
    /// so is the platform's own job. Where it is not, the flow prints the URL
    /// and lets the person carry it across.
    pub native_url_open: bool,
    /// PTY support.
    pub terminal: TerminalSupport,
}

impl Capabilities {
    /// The most restrictive profile: what a bare WASM host offers.
    pub const SANDBOXED: Self = Self {
        os_sandbox: false,
        background_processes: false,
        url_open: false,
        native_url_open: false,
        terminal: TerminalSupport::Unsupported,
    };

    /// What this binary's target permits.
    #[must_use]
    pub const fn current() -> Self {
        Self::for_target(Target::current())
    }

    /// What a target permits.
    ///
    /// A WebAssembly build gets none of the process capabilities whatever is
    /// underneath it: it cannot confine a child it cannot spawn, and it reaches
    /// a browser only through a host that has to be asked. Terminal support is
    /// the exception, and deliberately so;
    #[must_use]
    pub const fn for_target(target: Target) -> Self {
        let os = target.operating_system();
        let terminal = TerminalSupport::for_operating_system(os);
        match target {
            Target::Wasm(_) => Self {
                os_sandbox: false,
                background_processes: false,
                url_open: false,
                native_url_open: false,
                terminal,
            },
            Target::Native(_) => Self {
                os_sandbox: matches!(os, OperatingSystem::MacOs),
                background_processes: !matches!(os, OperatingSystem::Windows | OperatingSystem::Wasi),
                url_open: matches!(os, OperatingSystem::MacOs | OperatingSystem::Linux),
                native_url_open: matches!(os, OperatingSystem::MacOs),
                terminal,
            },
        }
    }
}

/// Everything the core needs from its host, assembled once at startup.
///
/// This is the single injection point. A crate that wants to read a file or
/// reach the network takes a `&Host`; it never reaches for `std` directly, which
/// is what keeps the core portable and testable.
#[derive(Clone)]
pub struct Host {
    capabilities: Capabilities,
    clock: Arc<dyn Clock>,
    files: Arc<dyn FileSystem>,
    directories: Option<Arc<dyn DirectoryTree>>,
    http: Arc<dyn HttpTransport>,
    process: Option<Arc<dyn ProcessSpawn>>,
    script_sandbox: Option<Arc<dyn ScriptSandbox>>,
    secrets: Arc<dyn SecretStore>,
    urls: Arc<dyn UrlOpener>,
    clipboard: Arc<dyn Clipboard>,
    terminal_title: Arc<dyn TerminalTitle>,
    operating_system_text: String,
    working_directory: Option<PathBuf>,
    profile: Option<trogonai_harness_types::Profile>,
}

impl Host {
    /// Starts a host description that has only the mandatory capabilities.
    #[must_use]
    pub fn builder(
        capabilities: Capabilities,
        clock: Arc<dyn Clock>,
        files: Arc<dyn FileSystem>,
        http: Arc<dyn HttpTransport>,
        secrets: Arc<dyn SecretStore>,
        urls: Arc<dyn UrlOpener>,
    ) -> HostBuilder {
        HostBuilder {
            host: Self {
                capabilities,
                clock,
                files,
                directories: None,
                http,
                process: None,
                script_sandbox: None,
                secrets,
                urls,
                clipboard: Arc::new(NoClipboard),
                terminal_title: Arc::new(NoTerminalTitle),
                operating_system_text: Target::current().operating_system().name().to_owned(),
                working_directory: None,
                profile: None,
            },
        }
    }

    /// The storage profile explicitly supplied by this host.
    #[must_use]
    pub fn profile(&self) -> Option<&trogonai_harness_types::Profile> {
        self.profile.as_ref()
    }

    /// Attaches storage selection without changing process-home semantics.
    #[must_use]
    pub fn with_profile(mut self, profile: trogonai_harness_types::Profile) -> Self {
        self.profile = Some(profile);
        self
    }

    /// What this host permits.
    #[must_use]
    pub fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    /// Time source.
    #[must_use]
    pub fn clock(&self) -> &dyn Clock {
        self.clock.as_ref()
    }

    /// File access, shared.
    ///
    /// A resolver outlives the call that built it and has to keep the host it
    /// asked alive, so it takes the handle rather than a borrow.
    #[must_use]
    pub fn file_system(&self) -> Arc<dyn FileSystem> {
        Arc::clone(&self.files)
    }

    /// File access.
    #[must_use]
    pub fn files(&self) -> &dyn FileSystem {
        self.files.as_ref()
    }

    /// Directory handles, absent on hosts that can only answer about paths.
    ///
    /// An `Option` rather than a fallback that re-resolves the path, because the
    /// callers of this are the ones that need a name to keep meaning the same
    /// thing between two calls. A host that cannot promise that should be asked
    /// something else, not answered as though it could.
    #[must_use]
    pub fn directories(&self) -> Option<&dyn DirectoryTree> {
        self.directories.as_deref()
    }

    /// [`Host::files`], shared, for a service that outlives this borrow, such
    /// as a tool component the host lends its filesystem to.
    #[must_use]
    pub fn shared_files(&self) -> Arc<dyn FileSystem> {
        Arc::clone(&self.files)
    }

    /// [`Host::directories`], shared, for a service that outlives this borrow,
    /// such as a tool component the host lends its directory tree to.
    #[must_use]
    pub fn shared_directories(&self) -> Option<Arc<dyn DirectoryTree>> {
        self.directories.clone()
    }

    /// Network transport.
    #[must_use]
    pub fn http(&self) -> &dyn HttpTransport {
        self.http.as_ref()
    }

    /// Credential storage.
    #[must_use]
    pub fn secrets(&self) -> &dyn SecretStore {
        self.secrets.as_ref()
    }

    /// URL launcher.
    #[must_use]
    pub fn urls(&self) -> &dyn UrlOpener {
        self.urls.as_ref()
    }

    /// The system clipboard, which declines everything unless the host supplied
    /// one.
    #[must_use]
    pub fn clipboard(&self) -> &dyn Clipboard {
        self.clipboard.as_ref()
    }

    /// The terminal's title bar, which ignores everything unless the host
    /// supplied one.
    #[must_use]
    pub fn terminal_title(&self) -> &dyn TerminalTitle {
        self.terminal_title.as_ref()
    }

    /// How this machine describes its operating system.
    ///
    /// Mirrors `host.operatingSystemText`. What is left here is the seam and the fallback.
    #[must_use]
    pub fn operating_system_text(&self) -> &str {
        &self.operating_system_text
    }

    /// Where the process was started, when the host knows.
    ///
    /// Asking is not something a crate that compiles for WebAssembly can do, and it is not
    /// something worth asking twice either, so the answer is settled once by whoever builds the
    /// host.
    ///
    /// Callers report it rather than guessing: the working directory and the workspace root are
    /// routinely different, and a model told the wrong one runs its commands somewhere else.
    #[must_use]
    pub fn working_directory(&self) -> Option<&Path> {
        self.working_directory.as_deref()
    }

    /// Time, shared.
    ///
    /// The borrowing accessor cannot be handed to something built once and held,
    /// which is what anything measuring against a budget across calls is.
    #[must_use]
    pub fn clock_source(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock)
    }

    /// Command spawning, absent on hosts that cannot run processes.
    ///
    /// Returning an `Option` rather than a stub that always errors means a tool
    /// that needs a subprocess can decline to advertise itself, instead of
    /// failing once the model has already called it.
    #[must_use]
    pub fn process(&self) -> Option<&dyn ProcessSpawn> {
        self.process.as_deref()
    }

    /// The sandbox that runs model-written programs, absent on hosts that
    /// cannot run one. Code mode is not offered without it.
    #[must_use]
    pub fn script_sandbox(&self) -> Option<&dyn ScriptSandbox> {
        self.script_sandbox.as_deref()
    }

    /// The same host with `sandbox` able to run model-written programs.
    #[must_use]
    pub fn with_script_sandbox(mut self, sandbox: Arc<dyn ScriptSandbox>) -> Self {
        self.script_sandbox = Some(sandbox);
        self
    }
}

/// Adds the optional capabilities to a [`Host`].
pub struct HostBuilder {
    host: Host,
}

impl HostBuilder {
    /// Supplies the profile used by profile-owned tools and context.
    #[must_use]
    pub fn with_profile(mut self, profile: trogonai_harness_types::Profile) -> Self {
        self.host.profile = Some(profile);
        self
    }

    /// Supplies optional storage selection without inventing a process home.
    #[must_use]
    pub fn with_optional_profile(mut self, profile: Option<trogonai_harness_types::Profile>) -> Self {
        self.host.profile = profile;
        self
    }

    /// Grants command spawning.
    #[must_use]
    pub fn with_process(mut self, process: Arc<dyn ProcessSpawn>) -> Self {
        self.host.process = Some(process);
        self
    }

    /// Grants a sandbox when one was selected, and none otherwise.
    #[must_use]
    pub fn with_optional_script_sandbox(mut self, sandbox: Option<Arc<dyn ScriptSandbox>>) -> Self {
        self.host.script_sandbox = sandbox;
        self
    }

    /// Grants directory handles.
    #[must_use]
    pub fn with_directories(mut self, directories: Arc<dyn DirectoryTree>) -> Self {
        self.host.directories = Some(directories);
        self
    }

    /// Replaces the launcher URLs and file paths are handed to.
    #[must_use]
    pub fn with_urls(mut self, urls: Arc<dyn UrlOpener>) -> Self {
        self.host.urls = urls;
        self
    }

    /// Grants a clipboard.
    #[must_use]
    pub fn with_clipboard(mut self, clipboard: Arc<dyn Clipboard>) -> Self {
        self.host.clipboard = clipboard;
        self
    }

    /// Grants control of the terminal's title.
    #[must_use]
    pub fn with_terminal_title(mut self, title: Arc<dyn TerminalTitle>) -> Self {
        self.host.terminal_title = title;
        self
    }

    /// Replaces the fallback description of the operating system with whatever
    /// the host was able to find out.
    #[must_use]
    pub fn with_operating_system_text(mut self, text: impl Into<String>) -> Self {
        self.host.operating_system_text = text.into();
        self
    }

    /// Records where the process was started.
    #[must_use]
    pub fn with_working_directory(mut self, path: impl Into<PathBuf>) -> Self {
        self.host.working_directory = Some(path.into());
        self
    }

    /// Finishes the host.
    #[must_use]
    pub fn build(self) -> Host {
        self.host
    }
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("capabilities", &self.capabilities)
            .field("operating_system_text", &self.operating_system_text)
            .field("working_directory", &self.working_directory)
            .field("process", &self.process.is_some())
            .field("directories", &self.directories.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_macos_can_confine_the_commands_it_spawns() {
        let macos = Capabilities::for_target(Target::Native(OperatingSystem::MacOs));
        assert!(macos.os_sandbox);
        assert!(macos.background_processes);
        assert!(macos.url_open);
        assert!(macos.native_url_open);
        assert_eq!(macos.terminal, TerminalSupport::Supported);

        let linux = Capabilities::for_target(Target::Native(OperatingSystem::Linux));
        assert!(!linux.os_sandbox);
        assert!(linux.background_processes);
        assert!(linux.url_open);
        assert_eq!(linux.terminal, TerminalSupport::Supported);
    }

    #[test]
    fn a_platform_that_opens_urls_does_not_always_open_them_itself() {
        let linux = Capabilities::for_target(Target::Native(OperatingSystem::Linux));
        assert!(
            linux.url_open && !linux.native_url_open,
            "xdg-open is a helper, not the platform"
        );
    }

    #[test]
    fn a_platform_without_a_pty_gets_no_background_processes_either() {
        for os in [OperatingSystem::Windows, OperatingSystem::Wasi] {
            let capabilities = Capabilities::for_target(Target::Native(os));
            assert!(!capabilities.background_processes, "{os:?}");
            assert!(!capabilities.url_open, "{os:?}");
            assert!(!capabilities.native_url_open, "{os:?}");
            assert_eq!(capabilities.terminal, TerminalSupport::Unsupported, "{os:?}");
        }
    }

    #[test]
    fn an_unrecognised_platform_is_offered_nothing_it_might_not_have() {
        let other = Capabilities::for_target(Target::Native(OperatingSystem::Other));
        assert!(!other.os_sandbox);
        assert!(!other.url_open);
        assert_eq!(other.terminal, TerminalSupport::Unsupported);
    }

    #[test]
    fn a_sandboxed_build_gets_none_of_the_platform_underneath_it() {
        for os in [OperatingSystem::Wasi, OperatingSystem::Other, OperatingSystem::Linux] {
            let capabilities = Capabilities::for_target(Target::Wasm(os));
            assert!(!capabilities.os_sandbox, "{os:?}");
            assert!(!capabilities.background_processes, "{os:?}");
            assert!(!capabilities.url_open, "{os:?}");
            assert!(!capabilities.native_url_open, "{os:?}");
        }
    }

    #[test]
    fn the_most_restrictive_profile_is_what_a_bare_wasm_build_resolves_to() {
        assert_eq!(
            Capabilities::SANDBOXED,
            Capabilities::for_target(Target::Wasm(OperatingSystem::Other))
        );
    }

    #[test]
    fn every_platform_has_something_to_call_itself() {
        for os in [
            OperatingSystem::MacOs,
            OperatingSystem::Linux,
            OperatingSystem::Windows,
            OperatingSystem::Wasi,
            OperatingSystem::Other,
        ] {
            assert!(!os.name().is_empty(), "{os:?}");
        }
    }

    #[cfg(feature = "memory")]
    #[test]
    fn a_host_asked_for_nothing_extra_still_answers_every_optional_call() {
        let host = memory::memory_host(memory::MemoryFileSystem::new());

        assert!(
            futures_executor::block_on(host.clipboard().copy("trogonai")).is_err(),
            "a host given no clipboard has none"
        );
        host.terminal_title().clear();
        assert_eq!(
            host.operating_system_text(),
            Target::current().operating_system().name()
        );
    }

    #[cfg(feature = "memory")]
    #[test]
    fn a_host_that_asked_the_platform_reports_what_it_found_rather_than_the_tag() {
        let host = Host::builder(
            Capabilities::SANDBOXED,
            Arc::new(memory::FixedClock::new()),
            Arc::new(memory::MemoryFileSystem::new()),
            Arc::new(memory::OfflineTransport),
            Arc::new(NoSecretStore),
            Arc::new(NoUrlOpener),
        )
        .with_operating_system_text("Darwin 25.6.0")
        .build();

        assert_eq!(host.operating_system_text(), "Darwin 25.6.0");
    }

    #[test]
    fn a_sandbox_still_knows_which_platform_is_underneath_it() {
        assert_eq!(
            Target::Wasm(OperatingSystem::Wasi).operating_system(),
            OperatingSystem::Wasi
        );
    }
}
