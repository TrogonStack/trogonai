//! The native terminal runtime that backs [`ShellTerminalWiring`] for
//! `shell` calls with `tty: true`. Two pieces of state are resolved once, at
//! construction: this machine's profile identity and its entropy device.
//! Everything else a call needs, the session's own directory handle and id,
//! its child capability, a clock, a timer, a cancel token, and the rest of
//! [`trogonai_harness_terminal::client::ClientHost`], is resolved fresh per call: the
//! session behind a registered [`ShellTool`](super::ShellTool) has not
//! necessarily started at registration time, and two open handles onto the
//! same private directory would be two sources of truth for the same bytes.
//!
//! `#[cfg(all(unix, not(target_arch = "wasm32")))]` because every native
//! primitive this depends on (a PTY and a unix-domain socket in
//! `trogonai-harness-host-native`) is gated the same way already.

use std::path::PathBuf;
use std::sync::Arc;

use trogonai_harness_contracts::ToolContext;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::{CancelToken, Tracer};
use trogonai_harness_host_native::background_process::NativeBackgroundProcesses;
use trogonai_harness_host_native::clock::{BlockingTimer, SystemClock};
use trogonai_harness_host_native::current_process::NativeCurrentProcess;
use trogonai_harness_host_native::entropy::SystemEntropy;
use trogonai_harness_host_native::env::ProcessEnvironment;
use trogonai_harness_host_native::host_launch::NativeHostLauncher;
use trogonai_harness_host_native::private_listener::NativePrivateListeners;
use trogonai_harness_host_native::private_state::NativePrivateRoots;
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName, Mode, SessionChildCapability};
use trogonai_harness_terminal::TransportRole;
use trogonai_harness_terminal::client::{self, ClientHost};
use trogonai_harness_terminal::store::naming::record_name;
use trogonai_harness_terminal::text::{AbsolutePath, AuthorityText, NotBoundedText};
use trogonai_harness_tooling::command_replay::ReplaySpoolStore;
use trogonai_harness_types::SessionId;

/// The session that owns terminals for a `tty: true` `shell` call right now,
/// resolved without blocking the caller.
///
/// Every transport that registers [`ShellTerminalSource`] keeps the session
/// behind its own kind of lock: `trogonai-agent ask` and the TUI behind a plain
/// [`std::sync::Mutex`] swapped in place as sessions open and close, ACP
/// behind a per-session async lock a commit is held under. This seam lets
/// [`ShellTerminalSource::new`] read whichever shape backs the call site's
/// session, rather than requiring a specific lock type.
pub trait TerminalOwnerSession {
    /// The store handle and session id backing terminal ownership right now,
    /// or `None` when nothing is open to own them, or they cannot be read
    /// without blocking.
    fn resolve(&self) -> Option<(Arc<dyn PrivateDirHandle>, SessionId)>;
}

impl TerminalOwnerSession for std::sync::Mutex<Option<NativeWritableSession>> {
    fn resolve(&self) -> Option<(Arc<dyn PrivateDirHandle>, SessionId)> {
        let guard = self.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_ref()
            .map(|session| (session.store().handle().clone(), session.active_id().clone()))
    }
}

use super::call::call;
use super::call_types::{ShellCallError, ShellCallResult, ShellExecutionContext};
use super::input::Input;
use super::tty::ShellTerminalWiring;

/// Why [`ShellTerminalSource::new`] could not assemble a source.
#[derive(Debug, thiserror::Error)]
pub enum NewShellTerminalSourceError {
    /// This machine's profile identity could not be named.
    #[error("this machine has no profile identity to hold terminal authority under")]
    NoProfileUser,
    /// The profile identity was not text a claim can carry.
    #[error(transparent)]
    Text(#[from] NotBoundedText),
    /// The machine's entropy device could not be opened.
    #[error(transparent)]
    Entropy(#[from] std::io::Error),
}

/// Everything a `tty: true` `shell` call needs besides the shared execution
/// context, resolved once at registration or fresh per call.
///
/// Constructed once at the registration site, before the session behind it
/// is necessarily open, so it cannot capture the session's own directory
/// handle or id at construction; both are read from `owner` fresh on every
/// call instead.
pub struct ShellTerminalSource {
    owner: Arc<dyn TerminalOwnerSession>,
    sessions_root: PathBuf,
    legacy_terminal_sessions_root: PathBuf,
    profile_user: AuthorityText,
    transport_role: TransportRole,
    entropy: SystemEntropy,
    tracer: Arc<Tracer>,
}

impl ShellTerminalSource {
    /// Assembles a source over `owner` and this machine's own profile
    /// identity.
    ///
    /// `owner` is the same handle the registration site holds for the
    /// session itself; this source only ever reads it, on each call, after
    /// the session has settled.
    ///
    /// # Errors
    ///
    /// See [`NewShellTerminalSourceError`].
    pub fn new(
        owner: Arc<dyn TerminalOwnerSession>,
        sessions_root: PathBuf,
        transport_role: TransportRole,
        tracer: Arc<Tracer>,
    ) -> Result<Self, NewShellTerminalSourceError> {
        let profile_user = AuthorityText::new(
            trogonai_harness_host_native::profile_user().ok_or(NewShellTerminalSourceError::NoProfileUser)?,
        )?;
        let entropy = SystemEntropy::open()?;
        Ok(Self {
            owner,
            legacy_terminal_sessions_root: sessions_root
                .parent()
                .unwrap_or(&sessions_root)
                .join("terminal-sessions"),
            sessions_root,
            profile_user,
            transport_role,
            entropy,
            tracer,
        })
    }
}

/// Runs one `shell` call, with fresh TTY wiring built from `source` when a
/// session is active for it, and without wiring otherwise.
///
/// "Without wiring" is not a silent downgrade: [`call`] already treats a
/// missing [`ShellTerminalWiring`] as [`ShellCallError::Unavailable`] the
/// moment `input.tty` is true, or the session it names turned out to be
/// TTY-backed. A `source` that has no active session yet, or whose
/// workspace root or capability cannot be resolved, only means this call
/// gets that same answer instead of one built on stale or half-formed state.
pub async fn call_with_terminal(
    source: Option<&ShellTerminalSource>,
    input: Input,
    exec: ShellExecutionContext<'_>,
    context: &ToolContext,
    replay_capability: Option<Arc<dyn ReplaySpoolStore>>,
) -> Result<ShellCallResult, ShellCallError> {
    let Some(source) = source else {
        return call(input, exec, None).await;
    };

    let Some((session_handle, session_id)) = source.owner.resolve() else {
        return call(input, exec, None).await;
    };
    let display_session_path = trogonai_harness_session::layout::session_dir(&source.sessions_root, &session_id)
        .display()
        .to_string();

    let Some(workspace_root) = context
        .primary_root()
        .and_then(|root| AbsolutePath::new(root.display().to_string()).ok())
    else {
        return call(input, exec, None).await;
    };

    let Ok(session_owner) = SessionChildCapability::init(session_handle, display_session_path, Mode::Writable).await
    else {
        return call(input, exec, None).await;
    };
    let mut owner = match input.session_id.as_deref() {
        Some(terminal_session_id) => {
            filing_owner(
                session_owner,
                &source.legacy_terminal_sessions_root,
                terminal_session_id,
            )
            .await
        }
        None => session_owner,
    };

    let clock = SystemClock::new();
    let timer = BlockingTimer;
    let settlement = CancelToken::new();
    let roots = NativePrivateRoots;
    let current_process = NativeCurrentProcess;
    let environment = ProcessEnvironment;
    let listeners = NativePrivateListeners;
    let process_provider = NativeBackgroundProcesses::new(Tracer::disabled());
    let host_launcher = NativeHostLauncher;
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &listeners,
        process_provider: &process_provider,
        host_launcher: &host_launcher,
        clock: &clock,
        timer: &timer,
        cancel: &settlement,
    };
    let mut terminal_client = client::Runtime::new(&host);

    let mut wiring = ShellTerminalWiring {
        terminal_client: &mut terminal_client,
        owner: &mut owner,
        durable_session_id: session_id,
        profile_user: source.profile_user.clone(),
        workspace_root,
        transport_role: source.transport_role,
        replay_capability,
        entropy: &source.entropy,
        clock: &clock,
        timer: &timer,
        cancel: &context.cancel,
        tracer: &source.tracer,
    };

    call(input, exec, Some(&mut wiring)).await
}

/// Where `terminal_session_id`'s record is filed: beside the session that
/// started it, or, for a terminal an earlier runtime started, in the directory of
/// its own that runtime kept it in.
async fn filing_owner(
    mut session_owner: SessionChildCapability,
    legacy_root: &std::path::Path,
    terminal_session_id: &str,
) -> SessionChildCapability {
    let Some(record) = SessionId::new(terminal_session_id)
        .ok()
        .and_then(|id| ManagedName::new(record_name(&id)).ok())
    else {
        return session_owner;
    };
    if session_owner
        .stat(ManagedChildKind::TerminalState, &record)
        .await
        .is_ok()
    {
        return session_owner;
    }
    let legacy_dir = legacy_root.join(terminal_session_id);
    let Ok(handle) = trogonai_harness_host_native::private_state::open_private_dir(&legacy_dir) else {
        return session_owner;
    };
    let Ok(mut legacy) = SessionChildCapability::init(handle, legacy_dir.display().to_string(), Mode::Writable).await
    else {
        return session_owner;
    };
    if legacy.stat(ManagedChildKind::TerminalState, &record).await.is_ok() {
        legacy
    } else {
        session_owner
    }
}

#[cfg(test)]
mod owner_tests;
