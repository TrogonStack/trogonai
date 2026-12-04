//! A scripted, successful tmux recovery: enough seam doubles to carry
//! `Backend::recover` and `Session::recover_tmux` all the way to `Ok(true)`.
//!
//! No such fixture existed anywhere in the crate before this file. Every
//! existing `tmux_session::backend` test double scripts a single call or an
//! explicit failure (`FixedListening` there always refuses `bind`, for
//! instance), and `native_session::supported_registry::registry`'s own
//! `test_seams` doc comment says outright that it has no scripted tmux
//! success to offer either. Built once here so a `remains_live == true` test
//! on `recover_tmux` and a scripted tmux `Started` test on `start` can share
//! the same success script instead of each hand-rolling their own.
//!
//! The scripted lifecycle history is deliberately the smallest one that
//! reaches `Ok(true)`: a single [`LifecycleKind::Prepared`] frame, so the
//! shell never reports itself ready ([`crate::native_session::tmux_frames::tmux_shell_pid`]
//! stays `None`) and the history never ends
//! ([`crate::native_session::tmux_frames::tmux_terminal_frame`] stays
//! `None`). That combination is what keeps `Session::recover_tmux`
//! (`native_session/session.rs`) out of both its early-return branches and
//! into the success path that binds a capture socket and returns `Ok(true)`.
//! The scripted pane's status line reports 80x24, matching
//! `Session::init_recovered`'s default `Dimensions`, so `reanchor_tmux_screen`
//! never needs a resize seam either.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_host::NoEnvironment;
use trogonai_harness_host::background_process::{BackgroundProcessError, BackgroundProcesses};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_file::MemoryPrivateFiles;
use trogonai_harness_host::private_listener::{
    PrivateConnection, PrivateListener, PrivateListenerError, PrivateListeners, Received,
};
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::process::ProcessSpawn;
use trogonai_harness_host::process::{Command, ExitStatus, ProcessError, ProcessOutput};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_types::process_token::ProcessInstanceToken;

use crate::tmux_session::{BackendSeams, LifecycleKind, ManifestWire, Paths, encode_lifecycle_frame};

pub(super) use crate::native_session::constants::{DURABLE_ROOT, IDENTITY, TRANSPORT_ROOT};
use crate::native_session::constants::{PANE_ID, PANE_PID, PANE_PROCESS_TOKEN};

/// The [`Paths`] every scripted reply and seeded file in this fixture
/// agrees with.
pub(super) fn paths() -> Paths {
    Paths::init(DURABLE_ROOT, TRANSPORT_ROOT, IDENTITY).expect("a well-formed identity")
}

fn token(text: &str) -> ProcessInstanceToken {
    text.parse().expect("a well-formed token")
}

/// A well-formed 22-field tmux pane status line, matching
/// [`crate::tmux_session::PANE_STATUS_FORMAT`]: 80x24 dimensions, at
/// `pane_id`/`pane_pid`, dead per `dead`.
fn status_line(pane_id: &str, pane_pid: &str, dead: bool) -> String {
    let session_name = format!("trogonai-{IDENTITY}");
    [
        session_name.as_str(),
        "terminal",
        pane_id,
        pane_pid,
        if dead { "1" } else { "0" },
        "",
        "80",
        "24",
        "0",
        "0",
        "1",
        "block",
        "0",
        "0",
        "0",
        "1",
        "0",
        "0",
        "0",
        "0",
        "0",
        "0",
    ]
    .join("|")
}

/// A `ProcessSpawn` double that answers a fixed, ordered script of replies,
/// ignoring the command it was actually asked to run.
struct Scripted {
    replies: Mutex<VecDeque<Result<ProcessOutput, ProcessError>>>,
}

impl Scripted {
    fn new(replies: Vec<Result<ProcessOutput, ProcessError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
        }
    }

    fn wrote(stdout: &str) -> Result<ProcessOutput, ProcessError> {
        Ok(ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: ExitStatus::Code(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }
}

#[async_trait]
impl ProcessSpawn for Scripted {
    async fn run(&self, _command: Command) -> Result<ProcessOutput, ProcessError> {
        self.replies
            .lock()
            .expect("a test lock is never poisoned")
            .pop_front()
            .unwrap_or_else(|| Err(ProcessError::SpawnFailed("the script ran out".to_owned())))
    }
}

/// A `BackgroundProcesses` double that always reports the scripted pane's
/// saved token.
struct Capturing(Result<ProcessInstanceToken, BackgroundProcessError>);

impl BackgroundProcesses for Capturing {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.0.clone()
    }
}

/// A connection whose one `receive_exact` call hands back `identity`.
///
/// No existing double in the crate plays this server-accepted role: the
/// nearest relative, `run_control_marker.rs`'s own `ScriptedConnection`,
/// answers a client-dialed connection instead, which is `receive_exact`
/// plus `respond`, not `receive_exact` alone.
struct FixtureConnection {
    identity: Vec<u8>,
}

#[async_trait]
impl PrivateConnection for FixtureConnection {
    async fn receive_exact(&mut self, len: usize, _within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        assert_eq!(
            self.identity.len(),
            len,
            "the capture handshake reads exactly the identity's length"
        );
        Ok(self.identity.clone())
    }

    async fn receive(&mut self, _within: Duration) -> Result<Received, PrivateListenerError> {
        unimplemented!("the fixture's capture connection is never read after its handshake")
    }

    async fn respond(&mut self, _bytes: &[u8]) -> Result<(), PrivateListenerError> {
        unimplemented!("the fixture's capture connection is never written to")
    }
}

/// A listener whose first `accept` immediately yields a
/// [`FixtureConnection`] carrying `identity`.
struct FixtureListener {
    identity: Vec<u8>,
}

#[async_trait]
impl PrivateListener for FixtureListener {
    async fn accept(&self, _within: Duration) -> Result<Option<Box<dyn PrivateConnection>>, PrivateListenerError> {
        Ok(Some(Box::new(FixtureConnection {
            identity: self.identity.clone(),
        })))
    }
}

/// A `PrivateListeners` double whose `bind` always succeeds.
///
/// No existing double answers `bind` this way anywhere in the crate:
/// `tmux_session::backend`'s own `FixedListening` always refuses it
/// (`Err(PrivateListenerError::Unsupported)`), since every existing
/// `begin_capture` test only exercises that refusal.
struct FixtureListeners {
    identity: Vec<u8>,
}

#[async_trait]
impl PrivateListeners for FixtureListeners {
    async fn bind(&self, _path: &Path) -> Result<Box<dyn PrivateListener>, PrivateListenerError> {
        Ok(Box::new(FixtureListener {
            identity: self.identity.clone(),
        }))
    }

    async fn is_listening(&self, _path: &Path) -> Result<bool, PrivateListenerError> {
        unimplemented!("the fixture's successful recovery never probes for a listener")
    }

    async fn connect(
        &self,
        _path: &Path,
        _within: Duration,
    ) -> Result<Box<dyn PrivateConnection>, PrivateListenerError> {
        unimplemented!("the fixture's successful recovery never dials out itself")
    }
}

/// Every owned seam a scripted, successful tmux recovery needs, bundled so
/// [`Self::seams`] can hand out a [`BackendSeams`] borrowing all of them.
pub(super) struct TmuxLaunchFixture {
    files: MemoryFileSystem,
    private_files: MemoryPrivateFiles,
    processes: Scripted,
    background_processes: Capturing,
    roots: MemoryPrivateRoots,
    listeners: FixtureListeners,
    clock: FixedClock,
    timer: FixedTimer,
    environment: NoEnvironment,
    tracer: Arc<Tracer>,
}

impl TmuxLaunchFixture {
    /// Builds a fixture scripted to carry `Backend::recover` and
    /// `Session::recover_tmux` all the way to `Ok(true)`.
    ///
    /// Seeds a matching manifest and a single-frame (`Prepared`) lifecycle
    /// history at [`paths`]'s artifact paths, a fake `tmux.sock` under
    /// `roots`, and a process script covering, in order: `probe`,
    /// `validate_namespace`'s two `show-options` reads, `inspect_pane`
    /// (once for `validate_owned_pane`, once for `capture_screen`),
    /// `capture-pane`, and `begin_capture`'s `pipe-pane`. Nothing past that
    /// point in `recover_tmux_after_pause`'s success path (`release`'s
    /// signal file, `accept_capture`'s handshake) spawns a process, so the
    /// script ends there.
    pub(super) fn successful_recovery() -> Self {
        let paths = paths();
        let manifest = ManifestWire {
            schema_version: 1,
            backend_identity: IDENTITY.to_owned(),
            session_name: paths.session_name.clone(),
            pane_id: PANE_ID.to_owned(),
            pane_pid: PANE_PID.to_owned(),
            pane_process_token: PANE_PROCESS_TOKEN.to_owned(),
        };
        let manifest_json = serde_json::to_string(&manifest).expect("serializable");
        let lifecycle_bytes = encode_lifecycle_frame(LifecycleKind::Prepared, 0);

        let files = MemoryFileSystem::new()
            .with_file(paths.manifest.clone(), manifest_json)
            .with_bytes(paths.lifecycle.clone(), lifecycle_bytes.to_vec());

        let socket_path = Path::new(&paths.socket);
        let socket_parent = socket_path.parent().expect("the socket path has a parent").to_owned();
        let socket_leaf = socket_path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .expect("the socket path has a file name");
        let socket_dir = MemoryPrivateDir::new();
        socket_dir.put_socket(socket_leaf, Mode::PRIVATE_FILE);
        let roots = MemoryPrivateRoots::new().with_root(socket_parent, socket_dir);

        let status = status_line(PANE_ID, PANE_PID, false);
        let processes = Scripted::new(vec![
            Scripted::wrote("tmux 3.2\n"),
            Scripted::wrote("1\n"),
            Scripted::wrote(&format!("{IDENTITY}\n")),
            Scripted::wrote(&status),
            Scripted::wrote(&status),
            Scripted::wrote(""),
            Scripted::wrote(""),
        ]);

        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            files,
            private_files: MemoryPrivateFiles::new(),
            processes,
            background_processes: Capturing(Ok(token(PANE_PROCESS_TOKEN))),
            roots,
            listeners: FixtureListeners {
                identity: IDENTITY.as_bytes().to_vec(),
            },
            clock,
            timer,
            environment: NoEnvironment,
            tracer: Arc::new(Tracer::new(Arc::new(FixedClock::new()))),
        }
    }

    /// Borrows every field as the [`BackendSeams`] `Backend::recover` and
    /// `Session::recover_tmux` take.
    pub(super) fn seams(&self) -> BackendSeams<'_> {
        BackendSeams {
            files: &self.files,
            private_files: &self.private_files,
            processes: &self.processes,
            background_processes: &self.background_processes,
            roots: &self.roots,
            listeners: &self.listeners,
            clock: &self.clock,
            timer: &self.timer,
            environment: &self.environment,
            tracer: &self.tracer,
        }
    }
}
