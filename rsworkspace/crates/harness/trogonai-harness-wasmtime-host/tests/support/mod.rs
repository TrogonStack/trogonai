//! Shared fixtures for the running-component tests.
//!
//! Finding and verifying the built artifacts lives in [`artifacts`]; the rest
//! builds the session stores and provider services those tests run against.
//!
//! Every test binary compiles this module and none uses all of it.
#![allow(dead_code)]

mod artifacts;
pub mod automatic_review;
pub mod runtime_note;

pub use artifacts::*;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Mode, Tracer};
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::durable_state_codec::encode_state;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{NativeEmbedSessionStore, SessionStore};
use trogonai_harness_types::ProviderId;
use trogonai_harness_types::{ModelId, Profile, SessionId, UnixMillis};
use trogonai_harness_wasmtime_host::{HostProviderLease, LeaseGeneration, ProviderLeaseBinding};

/// Hang guard, not a latency claim, for a wait on guest work or a worker's
/// readiness file. Those waits already fail when the guest errors or the
/// worker exits; this bound also covers compiling the embed component, which
/// a loaded machine stretches far past an idle one.
pub const HANG_GUARD: Duration = Duration::from_secs(120);

/// The system temporary directory with every symlink in it resolved.
///
/// The host opens a workspace or private-state path one component at a time
/// without following symlinks, so it refuses a path through a symlinked
/// directory. On macOS the temporary directory lives under `/var`, a symlink
/// to `/private/var`, so a workspace made under the unresolved path is refused
/// there and accepted on Linux.
pub fn temp_dir() -> PathBuf {
    std::fs::canonicalize(std::env::temp_dir()).expect("resolve the temporary directory")
}

/// The file tool components a workspace's file tools are served by, loaded as
/// roles admitted to `root`: what `--allow-workspace-files` composes.
///
/// # Panics
///
/// Panics when a component is not built or [`SKIP_ENV`] is set: callers are
/// ignored under `trogonai_skip_component_tests`.
pub async fn file_tool_roles(root: &Path) -> anyhow::Result<Arc<trogonai_harness_wasmtime_host::NativeToolRoles>> {
    let paths = trogonai_harness_wasmtime_host::FILE_TOOL_COMPONENTS
        .iter()
        .map(|name| {
            trogonai_harness_wasmtime_host::ToolComponentPath::new(
                required_component(name).expect("file tool component required"),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Arc::new(
        trogonai_harness_wasmtime_host::NativeToolRoles::load(&paths, Some(root)).await?,
    ))
}

/// The directory the file tool components are built into, for a bootstrap
/// that loads them by `--file-tool-components`.
pub fn file_tool_directory() -> PathBuf {
    required_component(trogonai_harness_wasmtime_host::FILE_TOOL_COMPONENTS[0])
        .expect("file tool component required")
        .parent()
        .expect("components live in a directory")
        .to_path_buf()
}

#[derive(Debug)]
struct TestMigration;

#[async_trait::async_trait]
impl MigrationSettings for TestMigration {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences::new(ModelId::new("rust/test1").expect("model"))
    }
}

/// An in-memory `~/.trogonai-agent` with an empty sessions directory.
pub fn session_home() -> Arc<MemoryPrivateDir> {
    let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, Mode::PRIVATE_DIR);
    home
}

/// The native session store over `home`, as a fresh process would open it.
///
/// Opening the same `home` twice is a restart: the second store sees what
/// the first one wrote.
pub fn native_session_store_in(home: &Arc<MemoryPrivateDir>) -> NativeEmbedSessionStore {
    let root = futures_executor::block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable))
        .expect("writable sessions root");
    let store = SessionStore::new(
        root,
        WorkspaceRoot::new("/workspace").expect("absolute root"),
        Arc::new(TestMigration),
    );
    let clock = FixedClock::new();
    NativeEmbedSessionStore::new(
        store,
        Arc::new(clock.clone()),
        Arc::new(FixedTimer::on(clock)),
        CancelToken::new(),
        Arc::new(Tracer::disabled()),
    )
}

/// The native session store over a home of its own.
pub fn native_session_store() -> NativeEmbedSessionStore {
    native_session_store_in(&session_home())
}

/// A host provider service whose backend owns any credential material.
pub fn host_provider_service(
    backend: Arc<dyn trogonai_harness_wasmtime_host::HostProviderBackend>,
) -> Arc<trogonai_harness_wasmtime_host::HostProviderService> {
    Arc::new(trogonai_harness_wasmtime_host::HostProviderService::new(
        ProviderId::Gateway,
        backend,
        HostProviderLease::new(ProviderLeaseBinding::new(
            ProviderId::Gateway,
            LeaseGeneration::new(1),
            None,
        )),
        Arc::new(FixedClock::new()),
    ))
}

/// A durable session `id`, encoded the way every session backend admits it.
/// The native store refuses a session updated before it was created, so the
/// session is always created at the dawn of time.
pub fn durable_session(id: &str, updated_at: i64) -> (SessionId, Vec<u8>) {
    let session_id = SessionId::new(id).expect("session id");
    let mut state = DurableSessionState::new(
        session_id.clone(),
        WorkspaceRoot::new("/workspace").expect("absolute root"),
        UnixMillis::new(0),
        DurableSessionPreferences::new(ModelId::new("rust/test1").expect("model")),
    );
    state.updated_at = UnixMillis::new(updated_at);
    let mut encoded = String::new();
    encode_state(&mut encoded, &state).expect("encode");
    (session_id, encoded.into_bytes())
}
