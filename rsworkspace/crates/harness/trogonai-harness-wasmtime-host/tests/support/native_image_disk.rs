use async_trait::async_trait;
use std::path::Path;
use std::sync::Arc;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host_native::{BlockingTimer, SystemClock};
use trogonai_harness_session::durable_state::DurableSessionPreferences;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{NativeEmbedSessionStore, SessionStore};
use trogonai_harness_types::ModelId;
use trogonai_harness_wasmtime_host::NativeSessionBackend;

#[derive(Debug)]
struct DiskSessionMigration;

#[async_trait]
impl MigrationSettings for DiskSessionMigration {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences::new(ModelId::new("rust/test1").expect("model"))
    }
}

pub async fn backend(home: &Path, workspace: &Path) -> anyhow::Result<Arc<NativeSessionBackend>> {
    let directory = trogonai_harness_host_native::open_private_dir(home)?;
    let root = SessionsRoot::from_home(directory.as_ref(), home, OpenMode::Writable).await?;
    Ok(Arc::new(NativeSessionBackend::new(NativeEmbedSessionStore::new(
        SessionStore::new(
            root,
            WorkspaceRoot::new(&workspace.to_string_lossy()).expect("workspace root"),
            Arc::new(DiskSessionMigration),
        ),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
        Arc::new(Tracer::disabled()),
    ))))
}
