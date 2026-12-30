use std::cell::Cell;

use super::*;
use futures_util::FutureExt;
use trogonai_harness_acp::wasm_sessions::{SessionEntry, StoredSession};
use trogonai_harness_session::{WorkspaceRoot, durable_state::DurableSessionPreferences};
use trogonai_harness_types::{ModelId, UnixMillis};

struct LostAcknowledgement(Cell<usize>);

#[async_trait::async_trait(?Send)]
impl WasmSessionStore for LostAcknowledgement {
    async fn load(&self, _: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        Err(StoreError::Unavailable)
    }

    async fn commit(&self, state: &DurableSessionState, expected: Option<&str>) -> Result<String, StoreError> {
        assert_eq!(expected, Some("original"));
        assert_eq!(state.id.as_str(), "child");
        self.0.set(self.0.get() + 1);
        std::future::pending().await
    }

    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
        Err(StoreError::Unavailable)
    }

    async fn remove(&self, _: &SessionId) -> Result<(), StoreError> {
        Err(StoreError::Unavailable)
    }
}

#[test]
fn cancelled_child_commit_fences_the_writer_until_reopen() {
    let state = DurableSessionState::new(
        SessionId::new("child").unwrap(),
        WorkspaceRoot::new("/workspace").unwrap(),
        UnixMillis::new(1),
        DurableSessionPreferences::new(ModelId::new("rust/test1").unwrap()),
    );
    let mut writer = PortableWriter {
        session: WasmSession {
            state,
            revision: Some("original".into()),
        },
        store: LostAcknowledgement(Cell::new(0)),
        failed: false,
    };
    let tracer = Tracer::disabled();
    assert!(
        writer
            .append_event(SessionUpdate::RecoveryCheckpointCleared, 2, &tracer)
            .now_or_never()
            .is_none()
    );
    assert!(matches!(
        writer
            .append_event(SessionUpdate::RecoveryCheckpointCleared, 3, &tracer)
            .now_or_never(),
        Some(Err(TurnWriteError::Unavailable))
    ));
    assert_eq!(writer.store.0.get(), 1);
    assert_eq!(writer.state().updated_at, UnixMillis::new(1));
    assert_eq!(writer.session.revision.as_deref(), Some("original"));
}
