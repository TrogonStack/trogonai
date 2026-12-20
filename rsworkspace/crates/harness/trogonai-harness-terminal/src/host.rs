//! The terminal host's own identity, endpoint selection, configuration, and
//! request-serving loop.
//!
//! # The registry seam
use async_trait::async_trait;
use futures_util::lock::Mutex;
use std::cell::RefCell;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::Poll;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::{Either, select};
use futures_util::stream::FuturesUnordered;
use futures_util::task::AtomicWaker;
use sha2::{Digest, Sha256};
use trogonai_harness_gateway::bounded::{CANCELLATION_POLL, cancellation};
use trogonai_harness_host::background_process::{BackgroundProcessError, BackgroundProcesses};
use trogonai_harness_host::process_lineage::{ProcessId, ProcessLineage};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_host::{
    CancelToken, Clock, CurrentProcess, CurrentProcessError, DurableError, Entropy, Environment, FileDescriptorBudget,
    FileDescriptorLimit, FileKind, FileSystem, FsError, HostFailureError, LeafName, LockError, Mode, PrivateConnection,
    PrivateDirHandle, PrivateListener, PrivateListenerError, PrivateListeners, PrivateRoots, PrivateStateError,
    PrivateStore, Stat, Timer, UserId,
};
use trogonai_harness_types::ProcessInstanceToken;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::process_token::TokenMatch;
use trogonai_harness_types::profile::Profile;

use crate::authority::{AuthorityClaim, ProcessOwner};
use crate::frame::{
    FrameHeader, HEADER_LEN, InvalidFrameHeaderError, UnreadableFrameError, UnsendableFrameError, decode_frame,
    encode_frame, project_result_for_capabilities,
};
use crate::host_policy::{IdentityEvidence, IdleFacts, PendingRequests, idle_eligible};
use crate::message::{CorrelationId, HostMessage, MessagePayload};
use crate::native_session::{SessionDriver, UnsupportedRegistry, WorkTracker};
use crate::operation::{MissingTerminalAuthorityError, PollStep, Step, TerminalBackend};
use crate::protocol::{
    CURRENT_PROTOCOL_REVISION, InvalidProtocolHelloError, InvalidProtocolRangeError, Negotiation, ProtocolCapabilities,
    ProtocolHello, ProtocolRange,
};
use crate::request::ActionRequest;
use crate::result::{ActionOutcome, StructuredError, StructuredErrorCode};
use crate::shell::Backend;
use crate::store::owner_identity::{OwnerIdentity, OwnerInstanceId};

use crate::constants::{
    ACCEPT_POLL, CLIENT_WRITE_TIMEOUT, DEFAULT_IDLE_GRACE_MS, DESIRED_FILE_DESCRIPTOR_LIMIT, HOST_DIR_NAME,
    HOST_READ_WAIT, IDENTITY_MAX_BYTES, IDENTITY_NAME, MAX_CONNECTION_REQUESTS, OWNER_POLL, SOCKET_PERMISSIONS,
    TRANSPORT_HASH_BYTES, TRANSPORT_HASH_CONTEXT,
};
pub use crate::constants::{ENDPOINT_NAME, INTERNAL_MODE, LOCK_NAME};

fn identity_leaf_name() -> LeafName {
    const { LeafName::from_static(IDENTITY_NAME) }
}

/// The socket's leaf name, for a caller in this crate that must stat or
/// remove it directly rather than through [`Paths`].
pub(crate) fn endpoint_leaf_name() -> LeafName {
    const { LeafName::from_static(ENDPOINT_NAME) }
}

/// The advisory lock's leaf name, for `client.rs`'s own retry loop around it.
pub(crate) fn lock_leaf_name() -> LeafName {
    const { LeafName::from_static(LOCK_NAME) }
}

/// Whether this host can back a terminal over a unix domain socket at all.
#[must_use]
pub fn is_supported() -> bool {
    trogonai_harness_host::TerminalSupport::for_operating_system(
        trogonai_harness_host::Target::current().operating_system(),
    )
    .is_supported()
}

/// Whether `raw_args` is exactly a launch into hidden terminal-host mode.
#[must_use]
pub fn is_internal_mode_raw(raw_args: &[&str]) -> bool {
    raw_args.len() == 2 && raw_args[1] == INTERNAL_MODE
}

/// Why an endpoint path cannot be used for a unix domain socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EndpointPathError {
    /// This host has no notion of a socket address length limit to check.
    #[error("this host cannot host a terminal over a unix domain socket")]
    Unsupported,
    /// The path is longer than `sockaddr_un` can hold on this platform.
    #[error("the endpoint path is longer than this host's socket address limit")]
    NameTooLong,
}

fn native_endpoint_path_limit(os: trogonai_harness_host::OperatingSystem) -> Option<usize> {
    match os {
        trogonai_harness_host::OperatingSystem::MacOs => Some(104),
        trogonai_harness_host::OperatingSystem::Linux => Some(108),
        _ => None,
    }
}

fn runtime_base(os: trogonai_harness_host::OperatingSystem) -> Option<&'static str> {
    match os {
        trogonai_harness_host::OperatingSystem::MacOs => Some("/private/tmp"),
        trogonai_harness_host::OperatingSystem::Linux => Some("/tmp"),
        _ => None,
    }
}

fn validate_endpoint_path_for_target(
    os: trogonai_harness_host::OperatingSystem,
    path: &Path,
) -> Result<(), EndpointPathError> {
    let limit = native_endpoint_path_limit(os).ok_or(EndpointPathError::Unsupported)?;
    if path.as_os_str().as_encoded_bytes().len() >= limit {
        return Err(EndpointPathError::NameTooLong);
    }
    Ok(())
}

/// Where a terminal host's socket lives, and whether that is the profile
/// location or a fallback chosen because the profile path was too long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointSelection {
    /// The `.trogonai-agent/terminal-host` directory under the profile, regardless of
    /// which root the socket itself ended up under.
    pub authority_root: PathBuf,
    /// The directory the socket and lock actually live in.
    pub transport_root: PathBuf,
    /// The socket's own path.
    pub endpoint_path: PathBuf,
    /// Whether `transport_root` is the runtime fallback rather than
    /// `authority_root`.
    pub uses_fallback: bool,
}

/// Chooses where a terminal host's socket should live.
///
/// The profile-rooted path is preferred. It is rejected only when it is too
/// long for `sockaddr_un`, in which case a location under the platform's
/// runtime directory is used instead, named from a hash of `home` so two
/// profiles never collide.
///
/// # Errors
///
/// Returns [`EndpointPathError`] when neither the profile path nor the
/// fallback path can be used.
pub fn resolve_endpoint_selection(
    os: trogonai_harness_host::OperatingSystem,
    home: &Path,
    uid: u32,
) -> Result<EndpointSelection, EndpointPathError> {
    resolve_profile_endpoint_selection(os, &Profile::in_home(home), uid)
}

/// Selects an endpoint within an explicitly composed storage profile.
///
/// # Errors
/// Returns an error when neither the profile nor runtime socket path is usable.
pub fn resolve_profile_endpoint_selection(
    os: trogonai_harness_host::OperatingSystem,
    profile: &Profile,
    uid: u32,
) -> Result<EndpointSelection, EndpointPathError> {
    let home = if profile.root().file_name().is_some_and(|name| name == Profile::DIR_NAME) {
        profile.root().parent().unwrap_or(profile.root())
    } else {
        profile.root()
    };
    let authority_root = profile.root().join(HOST_DIR_NAME);
    let profile_endpoint = authority_root.join(ENDPOINT_NAME);
    match validate_endpoint_path_for_target(os, &profile_endpoint) {
        Ok(()) => {
            return Ok(EndpointSelection {
                transport_root: authority_root.clone(),
                authority_root,
                endpoint_path: profile_endpoint,
                uses_fallback: false,
            });
        }
        Err(EndpointPathError::NameTooLong) => {}
        Err(err) => return Err(err),
    }

    let base = runtime_base(os).ok_or(EndpointPathError::Unsupported)?;
    let mut hasher = Sha256::new();
    hasher.update(
        if profile.root().file_name().is_some_and(|name| name == Profile::DIR_NAME) {
            TRANSPORT_HASH_CONTEXT
        } else {
            b"trogonai.terminal.custom-profile.transport.v1\0"
        },
    );
    hasher.update(home.as_os_str().as_encoded_bytes());
    let digest = hasher.finalize();
    let digest_hex = trogonai_harness_types::hex::encode(&digest[..TRANSPORT_HASH_BYTES]);
    let transport_root = Path::new(base).join(format!("trogonai-terminal-{uid}-{digest_hex}"));
    let endpoint_path = transport_root.join(ENDPOINT_NAME);
    validate_endpoint_path_for_target(os, &endpoint_path)?;
    Ok(EndpointSelection {
        authority_root,
        transport_root,
        endpoint_path,
        uses_fallback: true,
    })
}

/// Why a runtime transport directory cannot be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeDirError {
    /// The runtime transport location is not a plain directory.
    #[error("the runtime transport directory is not a directory this host can trust")]
    Unsafe,
    /// The host has no notion of who owns the directory.
    #[error("this host cannot say who owns the runtime transport directory")]
    OwnershipUnavailable,
    /// The directory is owned by a different account.
    #[error("the runtime transport directory belongs to a different user")]
    OwnerMismatch,
    /// The directory's permissions are not `0700`.
    #[error("the runtime transport directory's permissions are not the ones this host requires")]
    PermissionsUnsupported,
}

/// Which account a directory belongs to, from what was already asked about it.
///
/// This is what is left once the stat is supplied.
///
/// # Errors
pub fn directory_owner(stat: &Stat) -> Result<UserId, RuntimeDirError> {
    stat.owner.ok_or(RuntimeDirError::OwnershipUnavailable)
}

/// Confirms a runtime transport directory is a plain, owner-only directory
/// belonging to the calling user, given what was already asked about it.
///
/// This is what is left once it is supplied.
///
/// # Errors
///
/// Returns [`RuntimeDirError`] when the directory is not a directory, its
/// ownership cannot be read, it is not owned by `uid`, or it is not mode
/// `0700`.
pub fn validate_private_runtime_dir(stat: &Stat, uid: UserId) -> Result<(), RuntimeDirError> {
    if stat.kind != FileKind::Directory {
        return Err(RuntimeDirError::Unsafe);
    }
    let owner = directory_owner(stat)?;
    if owner != uid {
        return Err(RuntimeDirError::OwnerMismatch);
    }
    if stat.mode.bits() & 0o777 != Mode::PRIVATE_DIR.bits() {
        return Err(RuntimeDirError::PermissionsUnsupported);
    }
    Ok(())
}

fn host_dir_leaf_name() -> LeafName {
    const { LeafName::from_static(HOST_DIR_NAME) }
}

/// Why `Paths::open` could not establish where this terminal host's files
/// live.
#[derive(Debug, thiserror::Error)]
pub enum PathsError {
    /// This host cannot host a terminal over a unix domain socket.
    #[error("this host cannot host a terminal over a unix domain socket")]
    Unsupported,
    /// This host has no notion of who is running it.
    #[error(transparent)]
    CurrentProcess(#[from] CurrentProcessError),
    /// The endpoint path could not be resolved.
    #[error(transparent)]
    Endpoint(#[from] EndpointPathError),
    /// A root directory could not be opened from an absolute path.
    #[error(transparent)]
    Root(#[from] PrivateStateError),
    /// A profile-rooted directory could not be opened or created privately.
    #[error(transparent)]
    Directory(#[from] DurableError),
    /// The runtime transport directory could not be trusted.
    #[error(transparent)]
    RuntimeDir(#[from] RuntimeDirError),
    /// The runtime transport directory could not be inspected.
    #[error(transparent)]
    Host(#[from] HostFailureError),
}

/// Every directory a terminal host needs to run: its identity, its socket,
/// and its advisory lock.
pub struct Paths {
    host_dir: Arc<dyn PrivateDirHandle>,
    transport_dir: Option<Arc<dyn PrivateDirHandle>>,
    /// The `.trogonai-agent/terminal-host` directory under the profile, regardless of
    /// which root the socket itself ended up under.
    pub authority_root_path: PathBuf,
    /// The directory the socket and lock actually live in.
    pub transport_root_path: PathBuf,
    /// The socket's own path.
    pub endpoint_path: PathBuf,
}

impl Paths {
    /// Opens every directory a terminal host needs, creating the private ones
    /// that are not there yet.
    ///
    /// # Errors
    ///
    /// Returns [`PathsError`] when this host cannot host a terminal, when its
    /// own identity cannot be read, when the endpoint path cannot be
    /// resolved, or when a directory along the way could not be opened,
    /// created, or trusted.
    pub async fn open(
        roots: &dyn PrivateRoots,
        current_process: &dyn CurrentProcess,
        home: &Path,
    ) -> Result<Self, PathsError> {
        Self::open_profile(roots, current_process, &Profile::in_home(home)).await
    }

    /// Opens terminal authority under an explicitly selected profile.
    ///
    /// # Errors
    /// Returns the same private path failures as the default opener.
    pub async fn open_profile(
        roots: &dyn PrivateRoots,
        current_process: &dyn CurrentProcess,
        profile: &Profile,
    ) -> Result<Self, PathsError> {
        if !is_supported() {
            return Err(PathsError::Unsupported);
        }
        let uid = current_process.user()?;
        let selection = resolve_profile_endpoint_selection(
            trogonai_harness_host::Target::current().operating_system(),
            profile,
            uid.get(),
        )?;
        let parent = trogonai_harness_host::private_root::open_profile_parent(roots, profile, true)
            .await?
            .ok_or(HostFailureError::NotFound)?;
        let home = PrivateStore::new(parent).with_profile(profile)?;
        let trogonai_dir = home.child(&home.profile_directory()).await?.handle().clone();
        let host_dir = PrivateStore::new(Arc::clone(&trogonai_dir))
            .child(&host_dir_leaf_name())
            .await?
            .handle()
            .clone();
        let transport_dir = if selection.uses_fallback {
            Some(open_runtime_transport_dir(roots, &selection.transport_root, uid).await?)
        } else {
            None
        };

        Ok(Self {
            host_dir,
            transport_dir,
            authority_root_path: selection.authority_root,
            transport_root_path: selection.transport_root,
            endpoint_path: selection.endpoint_path,
        })
    }

    /// The directory the socket and lock actually live in: the runtime
    /// fallback when there is one, the profile-rooted host directory
    /// otherwise.
    #[must_use]
    pub fn endpoint_dir(&self) -> &Arc<dyn PrivateDirHandle> {
        self.transport_dir.as_ref().unwrap_or(&self.host_dir)
    }

    /// The `.trogonai-agent/terminal-host` directory, regardless of where the socket
    /// itself ended up.
    ///
    /// The advisory lock always lives here, never in the runtime fallback:
    /// `client.rs`'s `connect_or_start` needs this directory directly rather
    /// than through [`Self::endpoint_dir`].
    #[must_use]
    pub fn host_dir(&self) -> &Arc<dyn PrivateDirHandle> {
        &self.host_dir
    }
}

async fn open_runtime_transport_dir(
    roots: &dyn PrivateRoots,
    transport_root: &Path,
    uid: UserId,
) -> Result<Arc<dyn PrivateDirHandle>, PathsError> {
    let parent_path = transport_root
        .parent()
        .ok_or(PathsError::RuntimeDir(RuntimeDirError::Unsafe))?;
    let name = transport_root
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .ok_or(PathsError::RuntimeDir(RuntimeDirError::Unsafe))?;
    let leaf = LeafName::new(name).map_err(|_| PathsError::RuntimeDir(RuntimeDirError::Unsafe))?;

    let parent = roots.open_dir(parent_path)?;
    open_verified_private_runtime_dir(parent.as_ref(), &leaf, uid).await
}

async fn open_verified_private_runtime_dir(
    parent: &dyn PrivateDirHandle,
    name: &LeafName,
    uid: UserId,
) -> Result<Arc<dyn PrivateDirHandle>, PathsError> {
    let opened = parent
        .open_or_create_child_dir(name, Mode::PRIVATE_DIR)
        .await
        .map_err(|failure| match failure {
            HostFailureError::Symlink | HostFailureError::WrongKind => PathsError::RuntimeDir(RuntimeDirError::Unsafe),
            other => PathsError::Host(other),
        })?;
    let dir = opened.into_handle();
    verify_private_runtime_dir(dir.as_ref(), uid).await?;
    Ok(dir)
}

async fn verify_private_runtime_dir(dir: &dyn PrivateDirHandle, uid: UserId) -> Result<(), PathsError> {
    let stat = dir.stat().await?;
    validate_private_runtime_dir(&stat, uid)?;
    Ok(())
}

/// What a terminal host is configured with.
pub struct Config {
    /// Where background processes this host starts are tracked.
    pub process_provider: Arc<dyn BackgroundProcesses>,
    /// What this host says when a client connects.
    pub hello: ProtocolHello,
    /// How long an idle host waits before it exits on its own.
    pub idle_grace_ms: u64,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("process_provider", &"<dyn BackgroundProcesses>")
            .field("hello", &self.hello)
            .field("idle_grace_ms", &self.idle_grace_ms)
            .finish()
    }
}

/// Why a terminal host's configuration could not be read from the
/// environment.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ConfigError {
    /// `TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_MIN` is not a positive revision number.
    #[error("TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_MIN is not a valid protocol revision")]
    InvalidProtocolMinimum,
    /// `TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_CURRENT` is not a revision number.
    #[error("TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_CURRENT is not a valid protocol revision")]
    InvalidProtocolCurrent,
    /// `TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_CAPABILITIES` is not a capability bitset.
    #[error("TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_CAPABILITIES is not a valid capability bitset")]
    InvalidProtocolCapabilities,
    /// `TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS` is not a duration in milliseconds.
    #[error("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS is not a valid duration")]
    InvalidIdleGraceText,
    /// The configured idle grace period is zero.
    #[error("the idle grace period must be greater than zero")]
    InvalidIdleGrace,
    /// The configured protocol range runs backwards.
    #[error(transparent)]
    Range(#[from] InvalidProtocolRangeError),
    /// The configured hello requires a capability it cannot claim.
    #[error(transparent)]
    Hello(#[from] InvalidProtocolHelloError),
}

impl Config {
    /// Reads a terminal host's configuration from its environment, falling
    /// back to this build's own protocol range and capabilities.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when an environment variable is set to
    /// something that cannot be parsed, or to a protocol range or idle grace
    /// period that makes no sense.
    pub fn from_environment(
        process_provider: Arc<dyn BackgroundProcesses>,
        environment: &dyn trogonai_harness_host::env::Environment,
    ) -> Result<Self, ConfigError> {
        let mut minimum = ProtocolRange::LOCAL.minimum();
        let mut current = ProtocolRange::LOCAL.current();
        let mut capabilities = ProtocolCapabilities::KNOWN;
        let mut idle_grace_ms = DEFAULT_IDLE_GRACE_MS;

        if let Some(value) = environment.var("TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_MIN") {
            minimum = value.parse().map_err(|_| ConfigError::InvalidProtocolMinimum)?;
        }
        if let Some(value) = environment.var("TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_CURRENT") {
            current = value.parse().map_err(|_| ConfigError::InvalidProtocolCurrent)?;
        }
        if let Some(value) = environment.var("TROGONAI_AGENT_TERMINAL_HOST_PROTOCOL_CAPABILITIES") {
            let bits: u64 = value.parse().map_err(|_| ConfigError::InvalidProtocolCapabilities)?;
            capabilities = ProtocolCapabilities::from_bits(bits);
        }
        if let Some(value) = environment.var("TROGONAI_AGENT_TERMINAL_HOST_IDLE_MS") {
            idle_grace_ms = value.parse().map_err(|_| ConfigError::InvalidIdleGraceText)?;
        }
        if idle_grace_ms == 0 {
            return Err(ConfigError::InvalidIdleGrace);
        }

        let minimum = std::num::NonZeroU16::new(minimum).ok_or(ConfigError::InvalidProtocolMinimum)?;
        let range = ProtocolRange::new(minimum, current)?;
        let hello = ProtocolHello::new(range, capabilities, ProtocolCapabilities::from_bits(0))?;

        Ok(Self {
            process_provider,
            hello,
            idle_grace_ms,
        })
    }
}

/// What a terminal host leaves behind so the next launch can tell whether it
/// is still the one running.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct IdentityRecord {
    pid: String,
    process_token: String,
    instance: String,
    protocol_minimum: u16,
    protocol_current: u16,
}

/// Why a terminal host's identity file could not be written.
#[derive(Debug, thiserror::Error)]
pub enum WriteIdentityError {
    /// This host has no pid to report.
    #[error("this host has no pid to report")]
    PidUnavailable,
    /// This host's own process token could not be captured.
    #[error(transparent)]
    Process(#[from] BackgroundProcessError),
    /// The identity record could not be encoded.
    #[error("the identity record could not be encoded")]
    Encoding,
    /// The identity file could not be written durably.
    #[error(transparent)]
    Durable(#[from] DurableError),
}

/// Writes this host's identity file so the next launch can tell whether this
/// run is still the one behind the socket.
///
/// # Errors
///
/// Returns [`WriteIdentityError`] when this host has no pid to report, when
/// its own process token cannot be captured, or when the identity file could
/// not be written durably.
pub async fn write_identity(
    host_dir: &Arc<dyn PrivateDirHandle>,
    process_lineage: &dyn ProcessLineage,
    process_provider: &dyn BackgroundProcesses,
    range: ProtocolRange,
    instance: &str,
) -> Result<(), WriteIdentityError> {
    let pid = process_lineage.own_pid().ok_or(WriteIdentityError::PidUnavailable)?;
    let process_token = process_provider.capture_token(&pid.to_string())?;
    write_identity_record(host_dir, &pid, &process_token, instance, range).await
}

async fn write_identity_record(
    host_dir: &Arc<dyn PrivateDirHandle>,
    pid: &ProcessId,
    process_token: &ProcessInstanceToken,
    instance: &str,
    range: ProtocolRange,
) -> Result<(), WriteIdentityError> {
    let record = IdentityRecord {
        pid: pid.to_string(),
        process_token: process_token.to_string(),
        instance: instance.to_owned(),
        protocol_minimum: range.minimum(),
        protocol_current: range.current(),
    };
    let mut bytes = serde_json::to_vec(&record).map_err(|_| WriteIdentityError::Encoding)?;
    bytes.push(b'\n');

    PrivateStore::new(Arc::clone(host_dir))
        .replace(&identity_leaf_name(), &bytes)
        .await
        .map_err(WriteIdentityError::from)
}

/// Reads whether the host named in `host_dir`'s identity file is still
/// running.
///
/// The caller is expected to already hold `host.lock` before deciding
/// anything on the strength of this: nothing here is a promise the process
/// named will still be alive by the time that decision is acted on.
pub async fn identity_evidence(
    host_dir: &dyn PrivateDirHandle,
    process_provider: &dyn BackgroundProcesses,
) -> IdentityEvidence {
    let file = match host_dir.open_existing_child_file(&identity_leaf_name()).await {
        Ok(Some(file)) => file,
        Ok(None) => return IdentityEvidence::Absent,
        Err(_) => return IdentityEvidence::Unverifiable,
    };
    let Ok(bytes) = file.read_all(IDENTITY_MAX_BYTES).await else {
        return IdentityEvidence::Unverifiable;
    };
    let Ok(record) = serde_json::from_slice::<IdentityRecord>(&bytes) else {
        return IdentityEvidence::Unverifiable;
    };
    let Ok(token) = record.process_token.parse::<ProcessInstanceToken>() else {
        return IdentityEvidence::Unverifiable;
    };
    match process_provider.match_token(&record.pid, &token) {
        TokenMatch::Matched => IdentityEvidence::Live,
        TokenMatch::Missing | TokenMatch::Mismatched => IdentityEvidence::Dead,
        TokenMatch::Unavailable => IdentityEvidence::Unverifiable,
    }
}

/// Removes a dead host's socket and identity file.
///
/// The caller must hold `host.lock` and must have classified the identity as
/// absent or dead. This keeps destructive stale cleanup behind both proofs.
pub async fn remove_stale_artifacts(host_dir: &dyn PrivateDirHandle, endpoint_dir: &dyn PrivateDirHandle) {
    cleanup_endpoint(endpoint_dir).await;
    cleanup_identity(host_dir).await;
}

async fn cleanup_endpoint(host_dir: &dyn PrivateDirHandle) {
    let Ok(Some(stat)) = host_dir.stat_child(&endpoint_leaf_name()).await else {
        return;
    };
    if !is_socket_shaped(&stat) {
        return;
    }
    let _ = host_dir.remove_child(&endpoint_leaf_name()).await;
}

async fn cleanup_identity(host_dir: &dyn PrivateDirHandle) {
    let Ok(Some(stat)) = host_dir.stat_child(&identity_leaf_name()).await else {
        return;
    };
    if stat.kind != FileKind::File || stat.links != 1 {
        return;
    }
    let _ = host_dir.remove_child(&identity_leaf_name()).await;
}

/// Why the endpoint file's permissions could not be confirmed.
#[derive(Debug, Clone, thiserror::Error)]
pub enum EndpointPermissionsError {
    /// The endpoint is missing, is not socket-shaped, or is not mode `0600`.
    #[error("the endpoint file's permissions are not the ones this host requires")]
    Unsupported,
    /// The endpoint could not be inspected at all.
    #[error(transparent)]
    Host(#[from] HostFailureError),
}

/// Confirms the endpoint file exists, is socket-shaped, and is mode `0600`.
///
/// # Errors
///
/// Returns [`EndpointPermissionsError`] when the endpoint is missing, is not
/// socket-shaped, is not mode `0600`, or could not be inspected.
pub async fn verify_endpoint_permissions(host_dir: &dyn PrivateDirHandle) -> Result<(), EndpointPermissionsError> {
    let stat = host_dir
        .stat_child(&endpoint_leaf_name())
        .await?
        .ok_or(EndpointPermissionsError::Unsupported)?;
    if !is_socket_shaped(&stat) || stat.mode.bits() & 0o777 != SOCKET_PERMISSIONS.bits() {
        return Err(EndpointPermissionsError::Unsupported);
    }
    Ok(())
}

/// Whether `stat` is consistent with the leaf being a unix domain socket.
pub(crate) fn is_socket_shaped(stat: &Stat) -> bool {
    stat.kind == FileKind::Socket
}

/// What a running host keeps about its own idleness and the work in flight.
///
/// The `'host` parameter is the same one [`HostRuntime<'host>`] and
/// [`Connection<'host, R>`] already carry: it bounds every future
/// [`SessionDriver::drive`] queues here, since such a future is built from
/// borrowed seams that only live that long. Nothing else on this type
/// borrows anything, so `'host` costs the rest of the struct nothing.
#[derive(Debug)]
pub(crate) struct HostState {
    /// How long a host with nothing on it waits before it may stop.
    idle_grace: Duration,
    /// How many clients are attached.
    connected_clients: AtomicUsize,
    /// How many requests are waiting for an answer.
    pending_requests: AtomicUsize,
    /// How much work is still running.
    live_work: AtomicUsize,
    /// Bumped on every change to any of the counts above.
    generation: AtomicU64,
    /// Set once idleness has been confirmed for a full grace period.
    stopping: CancelToken,
    /// The next ticket an ordered mutation will be issued.
    next_ordered_ticket: AtomicU64,
    /// The ticket currently allowed to run.
    serving_ordered_ticket: AtomicU64,
}

impl HostState {
    /// A host that has just started: nothing attached, nothing running.
    #[must_use]
    pub(crate) fn new(idle_grace: Duration) -> Self {
        Self {
            idle_grace,
            connected_clients: AtomicUsize::new(0),
            pending_requests: AtomicUsize::new(0),
            live_work: AtomicUsize::new(0),
            generation: AtomicU64::new(0),
            stopping: CancelToken::new(),
            next_ordered_ticket: AtomicU64::new(0),
            serving_ordered_ticket: AtomicU64::new(0),
        }
    }

    /// What this host currently has on it.
    #[must_use]
    pub(crate) fn facts(&self) -> IdleFacts {
        IdleFacts {
            connected_clients: self.connected_clients.load(Ordering::Acquire),
            pending_requests: self.pending_requests.load(Ordering::Acquire),
            live_work: self.live_work.load(Ordering::Acquire),
        }
    }

    /// Whether [`idle_owner`] has confirmed this host may stop.
    #[must_use]
    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.is_cancelled()
    }

    /// The token [`idle_owner`] cancels, and every read loop in this module
    /// races its own wait against.
    #[must_use]
    pub(crate) const fn stopping(&self) -> &CancelToken {
        &self.stopping
    }

    fn note_changed(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Records that a client has connected.
    pub(crate) fn note_client_connected(&self) {
        self.connected_clients.fetch_add(1, Ordering::AcqRel);
        self.note_changed();
    }

    /// Records that a client has disconnected.
    pub(crate) fn note_client_disconnected(&self) {
        let previous = self.connected_clients.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "connected clients cannot go negative");
        self.note_changed();
    }

    /// Records that a request has been admitted onto a connection.
    pub(crate) fn note_request_started(&self) {
        self.pending_requests.fetch_add(1, Ordering::AcqRel);
        self.note_changed();
    }

    /// Records that a request has finished running, whether it was answered,
    /// failed, or called off.
    pub(crate) fn note_request_finished(&self) {
        let previous = self.pending_requests.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "pending requests cannot go negative");
        self.note_changed();
    }

    /// Claims the next ordered-mutation ticket.
    #[must_use]
    pub(crate) fn issue_ordered_mutation(&self) -> u64 {
        self.next_ordered_ticket.fetch_add(1, Ordering::AcqRel)
    }

    /// Waits until `ticket` is the one allowed to run.
    pub(crate) async fn await_ordered_mutation(&self, ticket: u64, timer: &dyn Timer) {
        while self.serving_ordered_ticket.load(Ordering::Acquire) != ticket {
            timer.sleep(CANCELLATION_POLL).await;
        }
    }

    /// Lets the ticket after `ticket` run.
    pub(crate) fn complete_ordered_mutation(&self, ticket: u64) {
        debug_assert_eq!(
            self.serving_ordered_ticket.load(Ordering::Acquire),
            ticket,
            "ordered mutations complete in the order they were issued"
        );
        self.serving_ordered_ticket.store(ticket + 1, Ordering::Release);
    }

    /// Waits for `ticket`'s turn and then lets the next one run, without
    /// running the mutation itself.
    pub(crate) async fn abandon_ordered_mutation(&self, ticket: u64, timer: &dyn Timer) {
        self.await_ordered_mutation(ticket, timer).await;
        self.complete_ordered_mutation(ticket);
    }
}

impl WorkTracker for HostState {
    fn update(&self, live: bool) {
        if live {
            self.live_work.fetch_add(1, Ordering::AcqRel);
        } else {
            let previous = self.live_work.fetch_sub(1, Ordering::AcqRel);
            debug_assert!(previous > 0, "live work cannot go negative");
        }
        self.note_changed();
    }
}

/// Polls `state` until it is idle-eligible and stays that way for a full
/// grace period, then marks it stopping.
///
/// The grace period is measured against `clock` because the executor is
/// single-threaded: a poll sleep can overrun, and counting only nominal
/// [`CANCELLATION_POLL`] ticks would stretch the grace well past its bound.
pub(crate) async fn idle_owner(state: &HostState, timer: &dyn Timer, clock: &dyn Clock) {
    while !state.is_stopping() {
        if !idle_eligible(state.facts()) {
            timer.sleep(CANCELLATION_POLL).await;
            continue;
        }

        let generation_at_start = state.generation.load(Ordering::Acquire);
        let started_at = clock.elapsed();
        let mut waited = Duration::ZERO;
        let mut interrupted = false;
        while waited < state.idle_grace {
            timer.sleep(CANCELLATION_POLL).await;
            waited = clock.elapsed().saturating_sub(started_at);
            if state.is_stopping() {
                return;
            }
            if state.generation.load(Ordering::Acquire) != generation_at_start || !idle_eligible(state.facts()) {
                interrupted = true;
                break;
            }
        }

        if !interrupted {
            state.stopping.cancel();
            return;
        }
    }
}

/// Bounds how long a write to `connection` may block.
fn apply_socket_timeout(connection: &mut dyn PrivateConnection) {
    let _ = connection.set_send_timeout(CLIENT_WRITE_TIMEOUT);
}

/// Whether `connection`'s peer is this process's own account.
pub(crate) fn peer_matches_current_user(
    connection: &dyn PrivateConnection,
    current_process: &dyn CurrentProcess,
) -> bool {
    let Ok(peer) = connection.peer_owner() else {
        return false;
    };
    let Ok(user) = current_process.user() else {
        return false;
    };
    peer.uid == user
}

/// Why the process holding a connection's peer end could not be reported.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PeerProcessOwnerError {
    /// This host has no way to ask a connection who its peer is.
    #[error("this host cannot ask who holds a connection's peer")]
    Unsupported,
    /// The platform answered the peer identity call and it did not resolve.
    #[error("the peer holding this connection could not be identified")]
    PeerIdentityUnavailable,
    /// The peer's own process token could not be captured.
    #[error(transparent)]
    Token(#[from] BackgroundProcessError),
    /// The peer's process id or token could not be recorded as an owner.
    #[error(transparent)]
    Owner(#[from] crate::authority::InvalidProcessOwnerError),
}

/// Who holds `connection`'s peer end, with a token proving it still does.
///
/// # Errors
///
/// Returns [`PeerProcessOwnerError::Unsupported`] on a connection with no
/// peer identity to report, [`PeerProcessOwnerError::PeerIdentityUnavailable`]
/// when the platform could not answer or reported no pid, and this
/// function's other variants when the peer's own process token could not be
/// captured or recorded.
pub(crate) fn peer_process_owner(
    connection: &dyn PrivateConnection,
    process_provider: &dyn BackgroundProcesses,
) -> Result<crate::authority::ProcessOwner, PeerProcessOwnerError> {
    let peer = match connection.peer_owner() {
        Ok(peer) => peer,
        Err(PrivateListenerError::Unsupported) => return Err(PeerProcessOwnerError::Unsupported),
        Err(_) => return Err(PeerProcessOwnerError::PeerIdentityUnavailable),
    };
    let Some(pid) = peer.pid else {
        return Err(PeerProcessOwnerError::PeerIdentityUnavailable);
    };
    let pid_text = pid.get().to_string();
    let token = process_provider.capture_token(&pid_text)?;
    Ok(crate::authority::ProcessOwner::new(pid.get(), token.to_string())?)
}

/// Reads `name` from the environment as a `u64`, answering `None` on
/// anything unset or unparseable.
fn test_correlation_from_environment(name: &str, environment: &dyn Environment) -> Option<u64> {
    environment.var(name)?.parse().ok()
}

/// What a test asked this host to pretend every owner's presence resolves
/// to, overriding whatever the real process table would otherwise say.
///
/// Lets a test force the two outcomes that are otherwise only reachable by
/// racing real process teardown: a signal source that can affirmatively say
/// the owner is gone ([`Self::Missing`]), and one that cannot say either way
/// ([`Self::Unavailable`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TestOwnerPresenceOverride {
    Missing,
    Unavailable,
}

impl TestOwnerPresenceOverride {
    fn as_token_match(self) -> TokenMatch {
        match self {
            Self::Missing => TokenMatch::Missing,
            Self::Unavailable => TokenMatch::Unavailable,
        }
    }
}

/// Reads `TROGONAI_AGENT_TERMINAL_TEST_OWNER_PRESENCE` for a forced owner-presence
/// outcome, so a test can inject identity/signal failure without a real
/// process to race.
fn test_owner_presence_override(environment: &dyn Environment) -> Option<TestOwnerPresenceOverride> {
    match environment.var("TROGONAI_AGENT_TERMINAL_TEST_OWNER_PRESENCE")?.as_str() {
        "missing" => Some(TestOwnerPresenceOverride::Missing),
        "unavailable" => Some(TestOwnerPresenceOverride::Unavailable),
        _ => None,
    }
}

/// Whether a test asked the accept loop to fail, by leaving the marker file
/// it names behind.
async fn test_accept_failure_requested(environment: &dyn Environment, files: &dyn FileSystem) -> bool {
    let Some(path) = environment.var("TROGONAI_AGENT_TERMINAL_TEST_ACCEPT_FAILURE_PATH") else {
        return false;
    };
    files.exists(Path::new(&path)).await
}

/// Whether a test asked the request-serving loop to fail at `point` for
/// `correlation_id`.
pub(crate) fn test_request_failure_requested(
    point: &str,
    correlation_id: CorrelationId,
    environment: &dyn Environment,
) -> bool {
    let Some(requested_point) = environment.var("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_POINT") else {
        return false;
    };
    if requested_point != point {
        return false;
    }
    test_correlation_from_environment("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_CORRELATION", environment)
        == Some(correlation_id.value())
}

/// The longest [`await_test_failure_release`] holds an injected failure. Longer
/// than any test waits before it creates the release file.
pub(crate) const TEST_FAILURE_HOLD_LIMIT: Duration = Duration::from_secs(30);

/// Holds an injected `response_write` failure until the file
/// `TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_RELEASE_PATH` names exists or
/// `stopping` is cancelled, so a test can observe what a request started before
/// its reply is lost. Gives up after [`TEST_FAILURE_HOLD_LIMIT`], so a test that
/// fails before it creates the file does not leave this host running. Does
/// nothing when that variable is unset.
pub(crate) async fn await_test_failure_release(
    stopping: &CancelToken,
    environment: &dyn Environment,
    files: &dyn FileSystem,
    timer: &dyn Timer,
) {
    let Some(path) = environment.var("TROGONAI_AGENT_TERMINAL_TEST_HOST_FAILURE_RELEASE_PATH") else {
        return;
    };
    let mut held = Duration::ZERO;
    while held < TEST_FAILURE_HOLD_LIMIT && !stopping.is_cancelled() && !files.exists(Path::new(&path)).await {
        timer.sleep(CANCELLATION_POLL).await;
        held += CANCELLATION_POLL;
    }
}

/// Sleeps for however many milliseconds `name` names, capped at five
/// seconds, or returns immediately when `name` is unset.
pub(crate) async fn maybe_delay_for_test(name: &str, environment: &dyn Environment, timer: &dyn Timer) {
    let Some(value) = environment.var(name) else {
        return;
    };
    let Ok(delay_ms) = value.parse::<u64>() else {
        return;
    };
    timer.sleep(Duration::from_millis(delay_ms.min(5_000))).await;
}

/// Marks that this host now holds the host lock, for a test waiting on the
/// marker file `TROGONAI_AGENT_TERMINAL_TEST_LOCK_HELD_MARKER` names. Does
/// nothing when that variable is unset. A marker that cannot be written is
/// ignored: the test waiting on it times out and says so.
async fn note_test_lock_held(environment: &dyn Environment, files: &dyn FileSystem) {
    let Some(path) = environment.var("TROGONAI_AGENT_TERMINAL_TEST_LOCK_HELD_MARKER") else {
        return;
    };
    let _ = files.write(Path::new(&path), b"").await;
}

/// Marks that `correlation_id`'s ordered mutation has been admitted, for a
/// test waiting at the barrier `TROGONAI_AGENT_TERMINAL_TEST_ORDER_BARRIER` names.
/// Does nothing when that variable is unset.
///
/// # Errors
///
/// Returns whatever writing the marker file fails with.
pub(crate) async fn note_test_ordered_admission(
    correlation_id: CorrelationId,
    environment: &dyn Environment,
    files: &dyn FileSystem,
) -> Result<(), FsError> {
    let Some(prefix) = environment.var("TROGONAI_AGENT_TERMINAL_TEST_ORDER_BARRIER") else {
        return Ok(());
    };
    let path = PathBuf::from(format!("{prefix}.{}.admitted", correlation_id.value()));
    files.write(&path, b"").await
}

/// Waits at the barrier `TROGONAI_AGENT_TERMINAL_TEST_ORDER_BARRIER` names until either
/// its release marker appears or `cancelled` is cancelled, when
/// `correlation_id` is one of the two a test asked to hold there. Does
/// nothing for any other correlation, or when that variable is unset.
///
/// # Errors
///
/// Returns whatever writing the readiness marker fails with.
pub(crate) async fn await_test_ordered_boundary(
    correlation_id: CorrelationId,
    cancelled: &CancelToken,
    environment: &dyn Environment,
    files: &dyn FileSystem,
    timer: &dyn Timer,
) -> Result<(), FsError> {
    let Some(prefix) = environment.var("TROGONAI_AGENT_TERMINAL_TEST_ORDER_BARRIER") else {
        return Ok(());
    };
    let value = correlation_id.value();
    let first_target =
        test_correlation_from_environment("TROGONAI_AGENT_TERMINAL_TEST_ORDER_HOLD_CORRELATION", environment);
    let second_target =
        test_correlation_from_environment("TROGONAI_AGENT_TERMINAL_TEST_ORDER_HOLD_CORRELATION_2", environment);
    if first_target != Some(value) && second_target != Some(value) {
        return Ok(());
    }

    let ready_path = PathBuf::from(format!("{prefix}.{value}.ready"));
    files.write(&ready_path, b"").await?;

    let release_path = PathBuf::from(format!("{prefix}.{value}.release"));
    while !cancelled.is_cancelled() {
        if files.exists(&release_path).await {
            return Ok(());
        }
        timer.sleep(CANCELLATION_POLL).await;
    }
    Ok(())
}

/// Everything [`run`] needs from the platform, bundled the way
/// [`crate::client::ClientHost`] bundles the client side's equivalent.
pub struct HostRuntime<'host> {
    /// Where a root directory is opened from an absolute path.
    pub roots: &'host dyn PrivateRoots,
    /// Who this process is, for the endpoint path this host resolves to.
    pub current_process: &'host dyn CurrentProcess,
    /// Where `HOME` and the test-only failure-injection variables are read
    /// from.
    pub environment: &'host dyn Environment,
    /// Where a test's ordered-mutation marker files are read and written.
    pub files: &'host dyn FileSystem,
    /// Who this process's own pid is, for the identity file.
    pub process_lineage: &'host dyn ProcessLineage,
    /// Where background processes this host starts are tracked, and where a
    /// connected peer's own token is captured.
    pub process_provider: &'host dyn BackgroundProcesses,
    /// Where this host's socket is bound and where connections arrive.
    pub listeners: &'host dyn PrivateListeners,
    /// What a wait for the advisory lock is measured against.
    pub clock: &'host dyn Clock,
    /// What every wait in this module is spent on.
    pub timer: &'host dyn Timer,
    /// Where this host's instance id comes from.
    pub entropy: &'host dyn Entropy,
    /// How many descriptors this host is allowed to hold at once, and where
    /// that ceiling is raised.
    pub file_descriptor_limit: &'host dyn FileDescriptorLimit,
    /// Where [`RequestTask::persist_cancellation`] logs a failed cancellation.
    pub tracer: &'host Tracer,
    /// Futures handed to [`SessionDriver::drive`], waiting for
    /// [`accept_loop`] to fold them into its own task set.
    ///
    /// Kept here rather than on [`HostState`] because [`Timer`]'s `Send +
    /// Sync` supertraits are load-bearing on this crate's boundary with
    /// `trogonai-harness-host`: the three `Timer` test doubles below hold `&HostState`
    /// directly, so any interior-mutable, `!Send` payload added to
    /// `HostState` itself would make those doubles `!Sync` and fail to
    /// implement `Timer` at all. Nothing holds `&HostRuntime` as a `Timer`,
    /// so this field carries no such obligation.
    queued_sessions: RefCell<Vec<Pin<Box<dyn Future<Output = ()> + 'host>>>>,
    queued_sessions_waker: AtomicWaker,
    owned_terminals: RefCell<Vec<(SessionId, Arc<dyn trogonai_harness_host::TerminalHandle>)>>,
    owner_leases: RefCell<Vec<OwnerLease>>,
}

/// A native terminal and the process that started it, which the terminal
/// does not outlive.
struct OwnerLease {
    session: SessionId,
    owner: ProcessOwner,
}

impl std::fmt::Debug for HostRuntime<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostRuntime").finish_non_exhaustive()
    }
}

impl<'host> HostRuntime<'host> {
    /// Builds a host runtime from the platform capabilities it needs.
    ///
    /// The composition root (native CLI terminal-host mode) constructs one of
    /// these, then builds a [`crate::native_session::SupportedHostRegistry`]
    /// that uses it as its [`crate::native_session::SessionDriver`] before
    /// handing both to [`run`].
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        roots: &'host dyn PrivateRoots,
        current_process: &'host dyn CurrentProcess,
        environment: &'host dyn Environment,
        files: &'host dyn FileSystem,
        process_lineage: &'host dyn ProcessLineage,
        process_provider: &'host dyn BackgroundProcesses,
        listeners: &'host dyn PrivateListeners,
        clock: &'host dyn Clock,
        timer: &'host dyn Timer,
        entropy: &'host dyn Entropy,
        file_descriptor_limit: &'host dyn FileDescriptorLimit,
        tracer: &'host Tracer,
    ) -> Self {
        Self {
            roots,
            current_process,
            environment,
            files,
            process_lineage,
            process_provider,
            listeners,
            clock,
            timer,
            entropy,
            file_descriptor_limit,
            tracer,
            queued_sessions: RefCell::new(Vec::new()),
            queued_sessions_waker: AtomicWaker::new(),
            owned_terminals: RefCell::new(Vec::new()),
            owner_leases: RefCell::new(Vec::new()),
        }
    }

    fn lease_to_owner(&self, session: SessionId, owner: ProcessOwner) {
        let mut leases = self.owner_leases.borrow_mut();
        leases.retain(|lease| lease.session != session);
        leases.push(OwnerLease { session, owner });
    }

    /// Takes every lease whose starting process is gone, with the terminal
    /// it still holds, and forgets every lease whose terminal was already
    /// released. A process this host cannot identify is kept: not being able
    /// to say is not evidence that it left.
    fn take_departed_owner_terminals(&self) -> Vec<(SessionId, Arc<dyn trogonai_harness_host::TerminalHandle>)> {
        let owned = self.owned_terminals.borrow();
        let mut departed = Vec::new();
        self.owner_leases.borrow_mut().retain(|lease| {
            let Some((_, handle)) = owned.iter().find(|(id, _)| *id == lease.session) else {
                return false;
            };
            let presence = test_owner_presence_override(self.environment)
                .map(TestOwnerPresenceOverride::as_token_match)
                .unwrap_or_else(|| lease.owner.presence(self.process_provider));
            match presence {
                TokenMatch::Matched | TokenMatch::Unavailable => true,
                TokenMatch::Missing | TokenMatch::Mismatched => {
                    departed.push((lease.session.clone(), Arc::clone(handle)));
                    false
                }
            }
        });
        departed
    }

    /// Drains every future queued by [`SessionDriver::drive`] since the
    /// last drain, for [`accept_loop`] to fold into its own task set.
    ///
    /// Draining rather than iterating in place means a `drive` call from
    /// inside one of those very futures, once polled, is picked up on the
    /// next pass rather than racing this method's own borrow of the queue.
    pub(crate) fn take_queued_sessions(&self) -> Vec<Pin<Box<dyn Future<Output = ()> + 'host>>> {
        std::mem::take(&mut self.queued_sessions.borrow_mut())
    }

    async fn wait_for_queued_session(&self, stopping: &CancelToken) {
        std::future::poll_fn(|cx| {
            if stopping.is_cancelled() || !self.queued_sessions.borrow().is_empty() {
                return Poll::Ready(());
            }
            self.queued_sessions_waker.register(cx.waker());
            if stopping.is_cancelled() || !self.queued_sessions.borrow().is_empty() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

impl<'host> SessionDriver<'host> for HostRuntime<'host> {
    fn drive(&self, future: Pin<Box<dyn Future<Output = ()> + 'host>>) {
        self.queued_sessions.borrow_mut().push(future);
        self.queued_sessions_waker.wake();
    }

    fn own_terminal(&self, session: &SessionId, handle: Arc<dyn trogonai_harness_host::TerminalHandle>) {
        let mut owned = self.owned_terminals.borrow_mut();
        owned.retain(|(id, _)| id != session);
        owned.push((session.clone(), handle));
    }

    fn release_terminal(&self, session: &SessionId, handle: &Arc<dyn trogonai_harness_host::TerminalHandle>) {
        self.owned_terminals
            .borrow_mut()
            .retain(|(id, existing)| id != session || !Arc::ptr_eq(existing, handle));
    }
}

/// The monotonic deadline shared by final terminal-owner cleanup.
#[derive(Debug, Clone, Copy)]
pub struct ShutdownDeadline(Duration);

impl ShutdownDeadline {
    fn new(clock: &dyn Clock) -> Self {
        Self(clock.elapsed().saturating_add(Duration::from_millis(
            u64::try_from(crate::native_session::GRACEFUL_CLOSE_MS).unwrap_or(800),
        )))
    }

    /// The part of the owner's cleanup budget that has not elapsed.
    pub fn remaining(self, clock: &dyn Clock) -> Duration {
        self.0.saturating_sub(clock.elapsed())
    }
}

/// Why [`run`] could not serve this host to completion.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// This host cannot host a terminal at all.
    #[error("this host cannot run a terminal host")]
    Unsupported,
    /// `HOME` is not set.
    #[error("HOME is not set")]
    HomeNotSet,
    /// A path this host needs could not be resolved or opened.
    #[error(transparent)]
    Paths(#[from] PathsError),
    /// Another instance of this same host is already running.
    #[error("a live terminal host is already running for this identity")]
    HostIdentityConflict,
    /// The endpoint could not be bound.
    #[error(transparent)]
    Listener(#[from] PrivateListenerError),
    /// The endpoint's permissions could not be confirmed once bound.
    #[error(transparent)]
    Permissions(#[from] EndpointPermissionsError),
    /// The identity file could not be written.
    #[error(transparent)]
    Identity(#[from] WriteIdentityError),
    /// The advisory lock could not be acquired.
    #[error(transparent)]
    Lock(#[from] LockError),
    /// The endpoint stopped accepting connections while the host was serving.
    #[error("the terminal host's endpoint stopped accepting connections")]
    AcceptFailed,
    /// Final cleanup could not settle before the owner deadline.
    #[error("the terminal owner's cleanup did not settle before its deadline")]
    ShutdownIncomplete,
    /// A test asked startup recovery to fail.
    #[error("the terminal host's startup recovery failed")]
    StartupRecoveryFailed,
    /// The registry this host serves could not be built.
    #[error("the terminal host's registry could not be built: {0}")]
    Registry(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// This host process once it holds the host lock: the owner every terminal
/// it starts is filed under.
///
/// Only [`run_with`] builds one, after the lock is held and any earlier
/// host is proven gone, so a registry recovering under it is the one
/// process allowed to change the terminals of owners that are gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostInstance {
    identity: OwnerIdentity,
}

impl HostInstance {
    /// The owner identity of this host process.
    #[must_use]
    pub const fn identity(&self) -> &OwnerIdentity {
        &self.identity
    }
}

/// Runs a terminal host until it stops itself or is asked to.
///
/// `runtime` is borrowed rather than owned so that `registry` may itself
/// hold a `&'host` reference into it (for example a
/// [`SessionDriver`](crate::native_session::SessionDriver) handle onto
/// [`HostRuntime`]'s own implementation) without the two fighting over who
/// owns `runtime`: a caller that built such a reference before calling
/// `run` could never also move `runtime` into it by value.
///
/// # Errors
///
/// See [`RunError`].
pub async fn run<'host, R: Registry + TerminalBackend>(
    config: Config,
    runtime: &'host HostRuntime<'host>,
    registry: R,
) -> Result<(), RunError> {
    run_with(config, runtime, |_instance, _tracker| async {
        Ok::<_, std::convert::Infallible>(registry)
    })
    .await
}

/// [`run`], building the registry only once this host holds the host lock,
/// so that recovery the registry runs on construction never races another
/// host, and every terminal it starts is filed under `build`'s
/// [`HostInstance`]. The supplied work tracker keeps the host alive while
/// those terminals have live work, even with no client connected.
///
/// # Errors
///
/// See [`run`]; [`RunError::Registry`] when `build` fails.
pub async fn run_with<'host, R, E, F, Fut>(
    config: Config,
    runtime: &'host HostRuntime<'host>,
    build: F,
) -> Result<(), RunError>
where
    R: Registry + TerminalBackend,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
    F: FnOnce(HostInstance, Rc<dyn WorkTracker>) -> Fut,
    Fut: Future<Output = Result<R, E>>,
{
    if !is_supported() {
        return Err(RunError::Unsupported);
    }
    ensure_file_descriptor_budget(runtime.file_descriptor_limit, runtime.tracer);
    run_supported(config, runtime, build).await
}

/// What this host's soft descriptor ceiling should be raised to, given the
/// ceilings it is running under, or [`None`] when it already has room enough.
///
/// Never asks for more than the hard ceiling, since only a privileged process may raise that.
const fn file_descriptor_limit_target(budget: FileDescriptorBudget) -> Option<u64> {
    let target = if budget.maximum() < DESIRED_FILE_DESCRIPTOR_LIMIT {
        budget.maximum()
    } else {
        DESIRED_FILE_DESCRIPTOR_LIMIT
    };
    if budget.current() < target { Some(target) } else { None }
}

/// Raises this host's soft descriptor ceiling towards
/// [`DESIRED_FILE_DESCRIPTOR_LIMIT`] before it starts serving.
fn ensure_file_descriptor_budget(limits: &dyn FileDescriptorLimit, tracer: &Tracer) {
    let budget = match limits.budget() {
        Ok(budget) => budget,
        Err(error) => {
            trace_log!(
                tracer,
                "terminal_host",
                "host file descriptor limit unavailable err={error}"
            );
            return;
        }
    };
    let Some(target) = file_descriptor_limit_target(budget) else {
        return;
    };
    if let Err(error) = limits.raise_to(target) {
        trace_log!(
            tracer,
            "terminal_host",
            "host file descriptor limit unchanged target={target} err={error}"
        );
    }
}

/// [`run`], once this target is known to support local sockets.
async fn run_supported<'host, R, E, F, Fut>(
    config: Config,
    runtime: &'host HostRuntime<'host>,
    build: F,
) -> Result<(), RunError>
where
    R: Registry + TerminalBackend,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
    F: FnOnce(HostInstance, Rc<dyn WorkTracker>) -> Fut,
    Fut: Future<Output = Result<R, E>>,
{
    let profile = trogonai_harness_host::selected_profile(runtime.environment)
        .map_err(|_| PathsError::Host(HostFailureError::WrongKind))?
        .ok_or(RunError::HomeNotSet)?;
    let paths = Paths::open_profile(runtime.roots, runtime.current_process, &profile).await?;

    let store = PrivateStore::new(Arc::clone(paths.host_dir()));
    let _lock = match store
        .lock(
            &lock_leaf_name(),
            Duration::ZERO,
            runtime.clock,
            runtime.timer,
            &CancelToken::new(),
        )
        .await
    {
        Ok(lock) => lock,
        Err(LockError::Busy) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    note_test_lock_held(runtime.environment, runtime.files).await;

    match identity_evidence(paths.host_dir().as_ref(), runtime.process_provider).await {
        IdentityEvidence::Live => return Err(RunError::HostIdentityConflict),
        IdentityEvidence::Unverifiable => return Err(RunError::HostIdentityConflict),
        IdentityEvidence::Absent | IdentityEvidence::Dead => {}
    }

    remove_stale_artifacts(paths.host_dir().as_ref(), paths.endpoint_dir().as_ref()).await;

    let pid = runtime
        .process_lineage
        .own_pid()
        .ok_or(WriteIdentityError::PidUnavailable)?;
    let process_token = runtime
        .process_provider
        .capture_token(&pid.to_string())
        .map_err(WriteIdentityError::from)?;
    let mut instance_bytes = [0_u8; 16];
    runtime.entropy.fill(&mut instance_bytes);
    let host = HostInstance {
        identity: OwnerIdentity::new(OwnerInstanceId::from_bytes(instance_bytes), pid, process_token),
    };
    maybe_delay_for_test(
        "TROGONAI_AGENT_TERMINAL_TEST_STARTUP_RECOVERY_DELAY_MS",
        runtime.environment,
        runtime.timer,
    )
    .await;
    if runtime
        .environment
        .var("TROGONAI_AGENT_TERMINAL_TEST_STARTUP_RECOVERY_FAILURE")
        .is_some()
    {
        return Err(RunError::StartupRecoveryFailed);
    }
    let state = Rc::new(HostState::new(Duration::from_millis(config.idle_grace_ms)));
    let tracker: Rc<dyn WorkTracker> = state.clone();
    let registry = build(host.clone(), tracker)
        .await
        .map_err(|error| RunError::Registry(error.into()))?;

    let listener = runtime.listeners.bind(&paths.endpoint_path).await?;

    if let Err(error) = verify_endpoint_permissions(paths.endpoint_dir().as_ref()).await {
        cleanup_endpoint(paths.endpoint_dir().as_ref()).await;
        cleanup_identity(paths.host_dir().as_ref()).await;
        return Err(error.into());
    }

    if let Err(error) = write_identity_record(
        paths.host_dir(),
        &host.identity().pid(),
        host.identity().token(),
        &host.identity().instance().to_string(),
        ProtocolRange::LOCAL,
    )
    .await
    {
        cleanup_endpoint(paths.endpoint_dir().as_ref()).await;
        cleanup_identity(paths.host_dir().as_ref()).await;
        return Err(error.into());
    }

    let registry = Mutex::new(registry);

    let outcome = accept_loop(&config, &state, &registry, runtime, listener.as_ref()).await;

    if outcome.is_ok() {
        trace_log!(runtime.tracer, "terminal_host", "host retiring idle=true");
        maybe_delay_for_test(
            "TROGONAI_AGENT_TERMINAL_TEST_IDLE_EXIT_DELAY_MS",
            runtime.environment,
            runtime.timer,
        )
        .await;
    }

    cleanup_identity(paths.host_dir().as_ref()).await;
    cleanup_endpoint(paths.endpoint_dir().as_ref()).await;

    outcome
}

/// One task in the top-level future this host drives: the idle owner, an
/// accepted connection running to completion, or the next accept attempt.
enum HostTask {
    /// [`idle_owner`] finished, meaning the host decided to stop.
    Idle,
    /// [`handle_client`] finished for one accepted connection.
    ClientDone,
    /// A future queued through [`SessionDriver::drive`] ran to completion.
    SessionDriven,
    /// [`end_terminals_of_departed_owners`] finished, because the host is
    /// stopping.
    OwnersWatched,
    /// [`SessionDriver::drive`] queued work for this loop to adopt.
    SessionQueued,
}

/// Accepts connections and drives them to completion, until [`HostState`]
/// says to stop.
///
/// Each connection future in turn drives its own, separate set of per-request futures,
/// described on [`Connection`].
///
/// A launched session's own driving future joins the same task set the same
/// way: [`HostRuntime::take_queued_sessions`] is drained once per pass, right
/// after the stop check, and each future it returns is wrapped so it reports
/// [`HostTask::SessionDriven`] the same way a finished connection reports
/// [`HostTask::ClientDone`].
async fn accept_loop<'c, 'host, R: Registry + TerminalBackend>(
    config: &Config,
    state: &'c HostState,
    registry: &'c Mutex<R>,
    runtime: &'c HostRuntime<'host>,
    listener: &dyn PrivateListener,
) -> Result<(), RunError> {
    let mut tasks: FuturesUnordered<Pin<Box<dyn Future<Output = HostTask> + '_>>> = FuturesUnordered::new();
    tasks.push(Box::pin(async {
        idle_owner(state, runtime.timer, runtime.clock).await;
        HostTask::Idle
    }));
    tasks.push(Box::pin(async {
        runtime.wait_for_queued_session(state.stopping()).await;
        HostTask::SessionQueued
    }));
    tasks.push(Box::pin(async {
        end_terminals_of_departed_owners(state, registry, runtime).await;
        HostTask::OwnersWatched
    }));
    let mut watching_session_queue = true;

    let mut accept_failed = false;
    loop {
        if state.is_stopping() {
            break;
        }
        if test_accept_failure_requested(runtime.environment, runtime.files).await {
            accept_failed = true;
            state.stopping().cancel();
            break;
        }
        for driven in runtime.take_queued_sessions() {
            tasks.push(Box::pin(async move {
                driven.await;
                HostTask::SessionDriven
            }));
        }
        if !watching_session_queue {
            tasks.push(Box::pin(async {
                runtime.wait_for_queued_session(state.stopping()).await;
                HostTask::SessionQueued
            }));
            watching_session_queue = true;
        }
        // Poll accepted clients and session work before waiting for another
        // connection. The native listener's bounded accept is blocking inside
        // one poll and returns `Ready(None)` at its deadline; putting it first
        // would therefore keep an already-accepted client's handshake from
        // ever receiving a poll.
        match select(pin!(tasks.next()), pin!(listener.accept(ACCEPT_POLL))).await {
            Either::Left((Some(HostTask::Idle), _)) => {}
            Either::Left((Some(HostTask::ClientDone), _)) => {}
            Either::Left((Some(HostTask::SessionDriven | HostTask::OwnersWatched), _)) => {}
            Either::Left((Some(HostTask::SessionQueued), _)) => {
                watching_session_queue = false;
            }
            Either::Left((None, _)) => {}
            Either::Right((Ok(Some(connection)), _)) => {
                state.note_client_connected();
                tasks.push(Box::pin(client_main(connection, config, state, registry, runtime)));
            }
            Either::Right((Ok(None), _)) => {}
            Either::Right((Err(PrivateListenerError::Unsupported), _)) => {
                return Err(RunError::Listener(PrivateListenerError::Unsupported));
            }
            Either::Right((Err(_failed), _)) => {
                accept_failed = true;
                state.stopping().cancel();
                break;
            }
        }
    }

    runtime.queued_sessions_waker.wake();
    let deadline = ShutdownDeadline::new(runtime.clock);
    let owned: Vec<_> = runtime
        .owned_terminals
        .borrow()
        .iter()
        .map(|(_, handle)| Arc::clone(handle))
        .collect();
    let ended = end_owned_terminals(&owned, deadline, runtime).await;
    for driven in runtime.take_queued_sessions() {
        tasks.push(Box::pin(async move {
            driven.await;
            HostTask::SessionDriven
        }));
    }
    let settle = async {
        futures_util::future::join(
            async {
                registry.lock().await.shutdown(deadline).await;
            },
            async { while tasks.next().await.is_some() {} },
        )
        .await;
    };
    match select(
        pin!(settle),
        pin!(async {
            runtime.timer.sleep(deadline.remaining(runtime.clock)).await;
        }),
    )
    .await
    {
        Either::Left(_) => {}
        Either::Right(_) => return Err(RunError::ShutdownIncomplete),
    }
    if !ended {
        return Err(RunError::ShutdownIncomplete);
    }
    if accept_failed {
        return Err(RunError::AcceptFailed);
    }
    Ok(())
}

/// Ends every terminal in `owned` under one shared `deadline`: a terminate to
/// each at once, bounded by half of what remains, then a close of each at
/// once, granted half of what remains as grace and bounded by the rest, so
/// escalation and reaping fit inside the deadline however many terminals
/// there are. Answers whether both phases finished in time.
async fn end_owned_terminals(
    owned: &[Arc<dyn trogonai_harness_host::TerminalHandle>],
    deadline: ShutdownDeadline,
    runtime: &HostRuntime<'_>,
) -> bool {
    let signals = futures_util::future::join_all(
        owned
            .iter()
            .map(|handle| handle.signal(trogonai_harness_host::TerminalSignal::Terminate)),
    );
    let signals_completed = matches!(
        select(
            pin!(signals),
            pin!(async {
                runtime.timer.sleep(deadline.remaining(runtime.clock) / 2).await;
            }),
        )
        .await,
        Either::Left(_)
    );
    let grace = deadline.remaining(runtime.clock) / 2;
    let closes = futures_util::future::join_all(owned.iter().map(|handle| handle.close(grace)));
    let closes_completed = matches!(
        select(
            pin!(closes),
            pin!(async {
                runtime.timer.sleep(deadline.remaining(runtime.clock)).await;
            }),
        )
        .await,
        Either::Left(_)
    );
    if !closes_completed {
        // A starved close thread may not have signalled anything yet, and
        // this process may exit before it ever does.
        for handle in owned {
            handle.force_kill();
        }
    }
    signals_completed && closes_completed
}

/// Ends each native terminal once the process that started it is gone, until
/// this host stops and its own final cleanup takes over.
///
/// A native terminal lives as long as the process that started it: the host
/// outliving that process would otherwise keep running work nobody can reach
/// any more. Each one is recorded lost before it is ended, so its durable
/// record says the owner went away rather than whatever the ending looked
/// like, and its output stays readable.
async fn end_terminals_of_departed_owners<R: Registry>(
    state: &HostState,
    registry: &Mutex<R>,
    runtime: &HostRuntime<'_>,
) {
    loop {
        runtime.timer.sleep(OWNER_POLL).await;
        if state.is_stopping() {
            return;
        }
        let departed = runtime.take_departed_owner_terminals();
        if departed.is_empty() {
            continue;
        }
        let mut ending = Vec::with_capacity(departed.len());
        for (session, handle) in departed {
            if registry.lock().await.begin_owner_departure(&session).await {
                ending.push((session, handle));
            }
        }
        let handles: Vec<_> = ending.iter().map(|(_, handle)| Arc::clone(handle)).collect();
        if !end_owned_terminals(&handles, ShutdownDeadline::new(runtime.clock), runtime).await {
            trace_log!(
                runtime.tracer,
                "terminal",
                "a departed owner's terminals did not end inside the owner deadline"
            );
        }
        for (session, _) in &ending {
            registry.lock().await.finish_owner_departure(session).await;
        }
    }
}

/// Runs one accepted connection to completion, and notes it as disconnected
/// once it finishes.
async fn client_main<'c, 'host, R: Registry + TerminalBackend>(
    connection: Box<dyn PrivateConnection>,
    config: &Config,
    state: &'c HostState,
    registry: &'c Mutex<R>,
    runtime: &'c HostRuntime<'host>,
) -> HostTask {
    let _ = handle_client(connection, config, state, registry, runtime).await;
    state.note_client_disconnected();
    HostTask::ClientDone
}

/// Why [`handle_client`] ended a connection without serving it further.
#[derive(Debug, thiserror::Error)]
enum HandleClientError {
    /// The peer is not this process's own account.
    #[error("the peer is not this process's own account")]
    ForeignPeer,
    /// The peer's owning process could not be identified.
    #[error(transparent)]
    PeerProcessOwner(#[from] PeerProcessOwnerError),
    /// The handshake could not be read.
    #[error(transparent)]
    Read(#[from] ReadMessageError),
    /// The peer's first message was not a hello.
    #[error("the peer's first message was not a hello")]
    HandshakeRequired,
    /// The hello reply could not be sent.
    #[error(transparent)]
    Encode(#[from] UnsendableFrameError),
    #[error(transparent)]
    Write(#[from] PrivateListenerError),
}

/// One client's connection, from handshake to the last of its requests
/// finishing.
async fn handle_client<'c, 'host, R: Registry + TerminalBackend>(
    mut io: Box<dyn PrivateConnection>,
    config: &Config,
    state: &'c HostState,
    registry: &'c Mutex<R>,
    runtime: &'c HostRuntime<'host>,
) -> Result<(), HandleClientError> {
    if !peer_matches_current_user(io.as_ref(), runtime.current_process) {
        return Err(HandleClientError::ForeignPeer);
    }
    let peer_process_owner = peer_process_owner(io.as_ref(), runtime.process_provider)?;
    apply_socket_timeout(io.as_mut());

    let client_message = match read_message(io.as_mut(), state.stopping(), runtime.timer).await? {
        Some(message) => message,
        None => return Ok(()),
    };
    let MessagePayload::Hello(client_hello) = *client_message.payload() else {
        return Err(HandleClientError::HandshakeRequired);
    };
    let negotiation = client_hello.negotiate(config.hello);
    let reply_revision = match negotiation {
        Negotiation::Compatible(compatible) => compatible.revision,
        Negotiation::Incompatible(_) => client_message.envelope().revision().min(CURRENT_PROTOCOL_REVISION),
    };
    let hello_frame = encode_frame(
        reply_revision,
        ProtocolCapabilities::from_bits(0),
        None,
        &MessagePayload::Hello(config.hello),
    )?;
    io.respond(&hello_frame).await?;

    let negotiated = match negotiation {
        Negotiation::Compatible(negotiated) => negotiated,
        Negotiation::Incompatible(_) => return Ok(()),
    };

    let mut connection = Connection::new(
        io,
        negotiated.revision,
        negotiated.capabilities,
        peer_process_owner,
        state,
        registry,
        runtime,
    );
    let mut seen = PendingRequests::default();

    loop {
        if state.is_stopping() {
            break;
        }

        let step = if connection.futures.is_empty() {
            match read_message(connection.io.as_mut(), state.stopping(), runtime.timer).await {
                Ok(Some(message)) => LoopStep::Message(message),
                Ok(None) => LoopStep::Disconnected,
                Err(_) => LoopStep::ReadFailed,
            }
        } else {
            let read = read_message(connection.io.as_mut(), state.stopping(), runtime.timer);
            match select(pin!(read), pin!(connection.futures.next())).await {
                Either::Left((Ok(Some(message)), _)) => LoopStep::Message(message),
                Either::Left((Ok(None), _)) => LoopStep::Disconnected,
                Either::Left((Err(_), _)) => LoopStep::ReadFailed,
                Either::Right((Some((correlation_id, result)), _)) => LoopStep::TaskFinished(correlation_id, result),
                Either::Right((None, _)) => LoopStep::Nothing,
            }
        };

        match step {
            LoopStep::Disconnected | LoopStep::ReadFailed => {
                connection.fail();
                break;
            }
            LoopStep::Nothing => {}
            LoopStep::Message(message) => {
                if !dispatch_message(&mut connection, message, negotiated.capabilities, &mut seen).await {
                    break;
                }
            }
            LoopStep::TaskFinished(correlation_id, result) => {
                connection.complete(correlation_id);
                match result {
                    TaskResult::Send(response) => {
                        if connection.send(correlation_id, response).await.is_err() {
                            connection.fail();
                            break;
                        }
                    }
                    TaskResult::Started { response, cleanup } => {
                        if connection.send(correlation_id, response).await.is_err() {
                            connection.cleanup_unreceived_start(cleanup).await;
                            connection.fail();
                            break;
                        }
                        runtime.lease_to_owner(cleanup.session_id, connection.peer_process_owner.clone());
                    }
                    TaskResult::Fail => {
                        connection.fail();
                        break;
                    }
                    TaskResult::Silent => {}
                }
            }
        }
    }

    connection.finish().await;
    Ok(())
}

/// Returns whether the connection should keep being served.
async fn dispatch_message<R: Registry + TerminalBackend>(
    connection: &mut Connection<'_, '_, R>,
    message: HostMessage,
    negotiated_capabilities: ProtocolCapabilities,
    seen: &mut PendingRequests,
) -> bool {
    if message.envelope().revision() != connection.revision {
        return false;
    }
    match message.payload() {
        MessagePayload::Cancel => {
            if let MessageKindCorrelation::Some(correlation_id) = correlation_of(&message) {
                connection.cancel(correlation_id);
            }
            true
        }
        MessagePayload::Request(request) => {
            let Some(correlation_id) = message.envelope().kind().correlation_id() else {
                return true;
            };
            if seen.add(correlation_id).is_err() {
                return false;
            }
            let mut request = (**request).clone();
            let rejection = rejection_code(
                &request,
                message.envelope().required_capabilities(),
                negotiated_capabilities,
            );
            request.attach_process_owner(connection.peer_process_owner.clone());
            connection.start(correlation_id, request, rejection).await.is_ok()
        }
        MessagePayload::Hello(_) | MessagePayload::Response(_) => false,
    }
}

/// A stand-in for `Option<CorrelationId>` local to [`dispatch_message`], so a
/// `Cancel` message with a malformed envelope is a no-op rather than a panic.
enum MessageKindCorrelation {
    Some(CorrelationId),
    None,
}

fn correlation_of(message: &HostMessage) -> MessageKindCorrelation {
    match message.envelope().kind().correlation_id() {
        Some(correlation_id) => MessageKindCorrelation::Some(correlation_id),
        None => MessageKindCorrelation::None,
    }
}

/// The refusal a request should carry before it ever reaches
/// [`RequestTask::execute`], or `None` if this protocol and this request are
/// compatible.
///
/// What the request needs is what the caller said it needs in the frame it sent, not what this
/// build would have asked for on the caller's behalf: a caller that never claimed to need
/// authority generations is speaking a protocol this host does not answer at all.
fn rejection_code(
    request: &ActionRequest,
    required_capabilities: ProtocolCapabilities,
    negotiated_capabilities: ProtocolCapabilities,
) -> Option<StructuredErrorCode> {
    if !required_capabilities.holds(ProtocolCapabilities::AUTHORITY_GENERATIONS) {
        return Some(StructuredErrorCode::ProtocolIncompatible);
    }
    if required_capabilities.missing_from(negotiated_capabilities).any() {
        return Some(StructuredErrorCode::UnsupportedHost);
    }
    if let ActionRequest::Start(start) = request
        && start.backend() == Backend::Tmux
        && !negotiated_capabilities.holds(ProtocolCapabilities::TMUX_RECOVERY)
    {
        return Some(StructuredErrorCode::ProtocolIncompatible);
    }
    None
}

/// Why [`read_message`] could not produce the next message.
#[derive(Debug, thiserror::Error)]
enum ReadMessageError {
    #[error(transparent)]
    Header(#[from] InvalidFrameHeaderError),
    #[error(transparent)]
    Decode(#[from] UnreadableFrameError),
    #[error("the read failed: {0}")]
    Read(PrivateListenerError),
}

async fn read_message(
    io: &mut dyn PrivateConnection,
    stopping: &CancelToken,
    timer: &dyn Timer,
) -> Result<Option<HostMessage>, ReadMessageError> {
    let Some(header_bytes) = race_stopping(stopping, timer, io.receive_exact(HEADER_LEN, HOST_READ_WAIT)).await else {
        return Ok(None);
    };
    let header_bytes = header_bytes.map_err(ReadMessageError::Read)?;
    let header = FrameHeader::decode(&header_bytes)?;
    let Some(payload_bytes) = race_stopping(
        stopping,
        timer,
        io.receive_exact(header.payload_len() as usize, HOST_READ_WAIT),
    )
    .await
    else {
        return Ok(None);
    };
    let payload_bytes = payload_bytes.map_err(ReadMessageError::Read)?;
    let mut bytes = header_bytes;
    bytes.extend_from_slice(&payload_bytes);
    Ok(Some(decode_frame(&bytes)?))
}

/// Runs `operation`, giving up with `None` if `stopping` fires first.
///
/// The single-flag sibling of [`crate::client`]'s own `race_cancellable`:
/// this module never races a per-request cancellation against a read, only
/// the host's own decision to stop.
async fn race_stopping<T>(stopping: &CancelToken, timer: &dyn Timer, operation: impl Future<Output = T>) -> Option<T> {
    if stopping.is_cancelled() {
        return None;
    }
    match select(pin!(cancellation(stopping, timer)), pin!(operation)).await {
        Either::Left(_) => None,
        Either::Right((value, _)) => Some(value),
    }
}

/// One outcome of a single pass through [`handle_client`]'s main loop,
/// computed before anything is applied to `connection` so the futures raced
/// to produce it are fully finished and dropped first.
enum LoopStep {
    /// The peer closed the connection, or this host decided to stop.
    Disconnected,
    /// The read itself failed.
    ReadFailed,
    /// A message arrived.
    Message(HostMessage),
    /// A request future resolved.
    TaskFinished(CorrelationId, TaskResult),
    /// Nothing to apply this pass.
    Nothing,
}

/// One request admitted on a [`Connection`], tracked so it can be found again
/// by its correlation id.
struct ActiveTask {
    correlation_id: CorrelationId,
    cancel: CancelToken,
}

/// What running one [`RequestTask`] came to, ready for whoever is driving its
/// connection to act on.
enum TaskResult {
    /// Send this back to the client.
    Send(ActionOutcome),
    Started {
        response: ActionOutcome,
        cleanup: Box<crate::request::CloseRequest>,
    },
    /// The request was called off before anything was ready to say; answer
    /// nothing.
    Silent,
    /// Something along the way could not be trusted; the connection itself
    /// should be torn down.
    Fail,
}

fn unreceived_start_cleanup(
    request: &crate::request::StartRequest,
    session_id: &trogonai_harness_types::SessionId,
) -> Option<crate::request::CloseRequest> {
    let persistence = request.persistence()?;
    let grant = persistence.grant();
    if !grant.controls().allows(crate::lifecycle::Action::Close) {
        return None;
    }
    Some(crate::request::CloseRequest {
        session_id: session_id.clone(),
        policy: crate::input::ClosePolicy::Force,
        authority: Some(crate::authority::AuthorityClaim {
            principal: grant.principal().clone(),
            actor: grant.actor(),
            generation: grant.generation(),
            proof: persistence.proof(),
            process_owner: None,
        }),
    })
}

type TaskFuture<'c> = Pin<Box<dyn Future<Output = (CorrelationId, TaskResult)> + 'c>>;

/// Why a request could not be admitted onto a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum StartTaskError {
    /// A test asked task admission to fail.
    #[error("a test asked task admission to fail")]
    Injected,
    /// This connection already has as many requests running as it allows.
    #[error("this connection already has as many requests running as it allows")]
    CapacityExceeded,
}

/// Why a response could not be sent.
#[derive(Debug, thiserror::Error)]
enum SendError {
    /// A test asked response encoding or writing to fail.
    #[error("a test asked response encoding or writing to fail")]
    Injected,
    #[error(transparent)]
    Encode(#[from] UnsendableFrameError),
    #[error(transparent)]
    Write(#[from] PrivateListenerError),
}

/// One client's connection: its wire state, and the requests presently
/// running on it.
struct Connection<'c, 'host, R> {
    io: Box<dyn PrivateConnection>,
    revision: u16,
    capabilities: ProtocolCapabilities,
    peer_process_owner: ProcessOwner,
    state: &'c HostState,
    registry: &'c Mutex<R>,
    runtime: &'c HostRuntime<'host>,
    active: Vec<ActiveTask>,
    futures: FuturesUnordered<TaskFuture<'c>>,
}

impl<'c, 'host, R: Registry + TerminalBackend> Connection<'c, 'host, R> {
    fn new(
        io: Box<dyn PrivateConnection>,
        revision: u16,
        capabilities: ProtocolCapabilities,
        peer_process_owner: ProcessOwner,
        state: &'c HostState,
        registry: &'c Mutex<R>,
        runtime: &'c HostRuntime<'host>,
    ) -> Self {
        Self {
            io,
            revision,
            capabilities,
            peer_process_owner,
            state,
            registry,
            runtime,
            active: Vec::new(),
            futures: FuturesUnordered::new(),
        }
    }

    /// Admits one request, starting the future that will run it.
    async fn start(
        &mut self,
        correlation_id: CorrelationId,
        request: ActionRequest,
        rejection: Option<StructuredErrorCode>,
    ) -> Result<(), StartTaskError> {
        if test_request_failure_requested("task_allocation", correlation_id, self.runtime.environment) {
            return Err(StartTaskError::Injected);
        }
        if self.active.len() >= MAX_CONNECTION_REQUESTS {
            return Err(StartTaskError::CapacityExceeded);
        }

        let ordered_ticket = request
            .requires_ordered_mutation()
            .then(|| self.state.issue_ordered_mutation());
        let cancel = CancelToken::new();
        self.active.push(ActiveTask {
            correlation_id,
            cancel: cancel.clone(),
        });
        self.state.note_request_started();

        if test_request_failure_requested("worker_start", correlation_id, self.runtime.environment) {
            if let Some(ticket) = ordered_ticket {
                self.state.abandon_ordered_mutation(ticket, self.runtime.timer).await;
            }
            self.complete(correlation_id);
            return Err(StartTaskError::Injected);
        }

        let task = RequestTask {
            correlation_id,
            request,
            rejection,
            cancel,
            ordered_ticket,
        };
        let state = self.state;
        let registry = self.registry;
        let runtime = self.runtime;
        self.futures.push(Box::pin(async move {
            let result = task.run(state, registry, runtime).await;
            (correlation_id, result)
        }));
        Ok(())
    }

    /// Asks the request named `correlation_id` to stop, if one is running.
    fn cancel(&mut self, correlation_id: CorrelationId) {
        if let Some(active) = self
            .active
            .iter()
            .find(|active| active.correlation_id == correlation_id)
        {
            active.cancel.cancel();
        }
    }

    /// Removes `correlation_id` from the active table and notes it finished.
    fn complete(&mut self, correlation_id: CorrelationId) {
        if let Some(index) = self
            .active
            .iter()
            .position(|active| active.correlation_id == correlation_id)
        {
            self.active.remove(index);
        }
        self.state.note_request_finished();
    }

    /// Marks this connection as no longer trustworthy.
    fn fail(&mut self) {}

    /// Sends one request's answer back to the client.
    async fn send(&mut self, correlation_id: CorrelationId, outcome: ActionOutcome) -> Result<(), SendError> {
        if test_request_failure_requested("response_encoding", correlation_id, self.runtime.environment) {
            return Err(SendError::Injected);
        }
        let compatible = project_result_for_capabilities(outcome, self.capabilities);
        let frame = encode_frame(
            self.revision,
            ProtocolCapabilities::from_bits(0),
            Some(correlation_id),
            &MessagePayload::Response(Box::new(compatible)),
        )?;
        if test_request_failure_requested("response_write", correlation_id, self.runtime.environment) {
            await_test_failure_release(
                self.state.stopping(),
                self.runtime.environment,
                self.runtime.files,
                self.runtime.timer,
            )
            .await;
            return Err(SendError::Injected);
        }
        self.io.respond(&frame).await?;
        Ok(())
    }

    /// Calls off every request still running and waits for each of them to
    /// finish, applying the same completion handling [`handle_client`]'s
    /// loop would have.
    async fn finish(&mut self) {
        for active in &self.active {
            active.cancel.cancel();
        }
        while let Some((correlation_id, result)) = self.futures.next().await {
            self.complete(correlation_id);
            if let TaskResult::Send(outcome) = result {
                let _ = self.send(correlation_id, outcome).await;
            } else if let TaskResult::Started { cleanup, .. } = result {
                self.cleanup_unreceived_start(cleanup).await;
            }
        }
    }

    async fn cleanup_unreceived_start(&self, request: Box<crate::request::CloseRequest>) {
        let cleanup = CancelToken::new();
        let result = self
            .registry
            .lock()
            .await
            .execute(&ActionRequest::Close(*request), &cleanup)
            .await;
        if !matches!(
            result,
            Ok(ActionOutcome::Success(crate::result::ActionResult::Close(_)))
        ) {
            trace_log!(
                self.runtime.tracer,
                "terminal",
                "an unreceived Start could not settle its owned terminal"
            );
        }
    }
}

/// One request admitted on a connection, running to what it answers.
///
/// `logCancellationFailure` is unported, not dropped; see the module doc for why.
struct RequestTask {
    correlation_id: CorrelationId,
    request: ActionRequest,
    rejection: Option<StructuredErrorCode>,
    cancel: CancelToken,
    ordered_ticket: Option<u64>,
}

/// Why [`RequestTask::execute`] did not produce an outcome.
///
/// Generic over `E`, the backend's own [`TerminalBackend::Error`], so a
/// registry whose backend error is a richer type than
/// [`MissingTerminalAuthorityError`] still fits: [`RequestTask::execute`] checks
/// authority itself before calling
/// [`TerminalBackend::begin_authorized`], so `Authority`'s payload stays
/// the concrete [`MissingTerminalAuthorityError`] regardless of what `E` is, and
/// [`RequestTask::run`]'s existing authority-denied mapping needs no change.
enum ExecuteError<E> {
    /// The backend refused to run this request at all.
    Authority(MissingTerminalAuthorityError),
    /// The backend's own logic failed once authority was shown. Host.rs has
    /// no generic way to render an arbitrary backend error into a specific
    /// [`StructuredErrorCode`], so this folds into the same plain
    /// [`TaskResult::Fail`] bucket an injected test failure already uses.
    Backend(E),
    /// A test asked operation execution to fail.
    Injected,
}

enum RequestStep {
    Computed(ActionOutcome),
    Failed,
}

impl RequestTask {
    /// Runs this request to completion, applying its ordered-mutation
    /// bookkeeping and cancellation persistence itself.
    async fn run<R: Registry + TerminalBackend>(
        self,
        state: &HostState,
        registry: &Mutex<R>,
        runtime: &HostRuntime<'_>,
    ) -> TaskResult {
        let mut cancellation_persisted = false;
        let mut body_failed = false;
        let mut computed = None;

        if let Some(ticket) = self.ordered_ticket {
            if note_test_ordered_admission(self.correlation_id, runtime.environment, runtime.files)
                .await
                .is_err()
            {
                state.await_ordered_mutation(ticket, runtime.timer).await;
                body_failed = true;
            } else {
                state.await_ordered_mutation(ticket, runtime.timer).await;
                if await_test_ordered_boundary(
                    self.correlation_id,
                    &self.cancel,
                    runtime.environment,
                    runtime.files,
                    runtime.timer,
                )
                .await
                .is_err()
                {
                    body_failed = true;
                }
            }
        }

        if !body_failed && !self.cancel.is_cancelled() {
            if test_request_failure_requested("result_allocation", self.correlation_id, runtime.environment) {
                body_failed = true;
            } else {
                let step = match self.rejection {
                    Some(code) => RequestStep::Computed(ActionOutcome::Failure(StructuredError {
                        action: self.request.action(),
                        code,
                        session_id: None,
                        retryable: false,
                    })),
                    None => match self.execute(registry, runtime).await {
                        Ok(outcome) => RequestStep::Computed(outcome),
                        Err(ExecuteError::Authority(MissingTerminalAuthorityError)) => {
                            RequestStep::Computed(ActionOutcome::Failure(StructuredError {
                                action: self.request.action(),
                                code: StructuredErrorCode::AuthorityDenied,
                                session_id: None,
                                retryable: false,
                            }))
                        }
                        Err(ExecuteError::Backend(_)) => RequestStep::Failed,
                        Err(ExecuteError::Injected) => RequestStep::Failed,
                    },
                };
                match step {
                    RequestStep::Failed => body_failed = true,
                    RequestStep::Computed(result) => {
                        if self.rejection.is_none() && self.cancel.is_cancelled() {
                            cancellation_persisted = true;
                            self.persist_cancellation(registry, runtime.tracer).await;
                        }
                        computed = Some(result);
                    }
                }
            }
        }

        if let Some(ticket) = self.ordered_ticket {
            state.complete_ordered_mutation(ticket);
        }

        if !cancellation_persisted && self.rejection.is_none() && self.cancel.is_cancelled() {
            self.persist_cancellation(registry, runtime.tracer).await;
        }

        if body_failed {
            TaskResult::Fail
        } else if let Some(outcome) = computed {
            if let (ActionRequest::Start(request), ActionOutcome::Success(crate::result::ActionResult::Start(started))) =
                (&self.request, &outcome)
                && let Some(cleanup) = unreceived_start_cleanup(request, &started.session.session_id)
            {
                TaskResult::Started {
                    cleanup: Box::new(cleanup),
                    response: outcome,
                }
            } else {
                TaskResult::Send(outcome)
            }
        } else if self.cancel.is_cancelled() && matches!(self.request, ActionRequest::Start(_)) {
            TaskResult::Send(ActionOutcome::Failure(StructuredError {
                action: crate::lifecycle::Action::Start,
                code: StructuredErrorCode::Cancelled,
                session_id: None,
                retryable: false,
            }))
        } else {
            TaskResult::Silent
        }
    }

    /// Runs this request's action against `registry`.
    ///
    /// The lock is dropped between [`TerminalBackend::begin_authorized`] and
    /// [`TerminalBackend::finish_authorized`], for however long
    /// [`TerminalBackend::poll_pending`] takes: upstream's own concurrency
    /// comes from a real OS thread per request plus a per-session mutex held
    /// only briefly, never across a sleep, and one `Mutex<R>` held across a
    /// whole pending wait or start is not that, whatever else it gets right.
    /// Calls [`TerminalBackend::begin_authorized`] directly rather than the
    /// combined [`TerminalBackend::execute`]: that method's own doc comment
    /// says no implementor writes it, since it exists only to check
    /// authority before calling `begin_authorized`. Doing that check here
    /// instead keeps the authority check's own error type concrete, so
    /// `Authority`'s payload does not have to travel through `R::Error`.
    async fn execute<R: TerminalBackend>(
        &self,
        registry: &Mutex<R>,
        runtime: &HostRuntime<'_>,
    ) -> Result<ActionOutcome, ExecuteError<R::Error>> {
        if test_request_failure_requested("operation_execution", self.correlation_id, runtime.environment) {
            return Err(ExecuteError::Injected);
        }
        self.request.shows_authority().map_err(ExecuteError::Authority)?;
        let step = registry
            .lock()
            .await
            .begin_authorized(&self.request, &self.cancel)
            .await
            .map_err(ExecuteError::Backend)?;
        let pending = match step {
            Step::Done(outcome) => return Ok(outcome),
            Step::Pending(pending) => pending,
        };
        let mut pending = pending;
        let polled = loop {
            match R::poll_pending(&mut pending, &self.cancel).await {
                PollStep::Done(polled) => break polled,
                PollStep::Continue => {
                    runtime.timer.sleep(Duration::from_millis(5)).await;
                }
            }
        };
        registry
            .lock()
            .await
            .finish_authorized(pending, polled)
            .await
            .map_err(ExecuteError::Backend)
    }

    /// Tells the registry this request's authority claim, if any, is being
    /// given up, tracing the attempt if it fails.
    async fn persist_cancellation<R: Registry>(&self, registry: &Mutex<R>, tracer: &Tracer) {
        let Some(claim) = self.request.claim() else {
            return;
        };
        let Some(session_id) = self.request.authority_session_id() else {
            return;
        };
        if let Err(err) = registry.lock().await.cancel_authorized(session_id, claim).await {
            trace_log!(
                tracer,
                "terminal_host",
                "cancellation persistence failed correlation={} session={} err={}",
                self.correlation_id.value(),
                session_id,
                err
            );
        }
    }
}

/// What [`RequestTask::persist_cancellation`] needs from whatever backs this
/// host's requests, once a request's authority claim is being given up.
///
/// See the module doc's "The registry seam" section for why the comptime choice becomes a type
/// parameter here instead of a second trait object.
///
/// `pub`, not `pub(crate)`: [`run`]'s `R` crosses the `trogonai-harness-terminal` crate
/// boundary, since `trogonai-harness-acp` and the WASI Preview 3 guests construct the host from outside
/// this crate and so are the ones naming `R` and supplying the registry.
#[async_trait(?Send)]
pub trait Registry {
    /// Why giving up a claim's authority could not be recorded.
    type CancelError: std::fmt::Display;

    /// Final owner teardown, after native controls have released waiters.
    async fn shutdown(&mut self, _deadline: ShutdownDeadline) {}

    /// Records `session_id` lost because the process that started it is gone,
    /// before its terminal is ended. Answers whether it is a session that
    /// ends with that process; one that outlives it by design answers `false`
    /// and is left alone.
    async fn begin_owner_departure(&mut self, _session_id: &SessionId) -> bool {
        false
    }

    /// Releases what `session_id` still holds once the terminal of its
    /// departed owner has been ended.
    async fn finish_owner_departure(&mut self, _session_id: &SessionId) {}

    /// Tells this registry that `claim`, held under `session_id`, is being
    /// given up.
    ///
    /// # Errors
    ///
    /// Whatever recording the surrender goes wrong with.
    async fn cancel_authorized(
        &mut self,
        session_id: &SessionId,
        claim: &AuthorityClaim,
    ) -> Result<(), Self::CancelError>;
}

#[async_trait(?Send)]
impl Registry for UnsupportedRegistry {
    /// A host that cannot run terminals has nothing to cancel, whatever is
    /// asked of it, so it has nothing to fail with either.
    type CancelError = std::convert::Infallible;

    async fn cancel_authorized(
        &mut self,
        _session_id: &SessionId,
        _claim: &AuthorityClaim,
    ) -> Result<(), Self::CancelError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
