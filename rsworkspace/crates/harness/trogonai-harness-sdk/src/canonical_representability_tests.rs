use super::*;

use std::collections::BTreeMap;
use std::future::Future;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_util::task::noop_waker_ref;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::durable_state::DurableHistory;
use trogonai_harness_types::execution::ToolExecutionStep;
use trogonai_harness_types::reads::ReadCoverage;
use trogonai_harness_types::tool_output::ToolResultObservations;
use trogonai_harness_types::{
    AssistantHistoryTurn, HistoryTurn, PersistedToolResult, PersistedToolStatus, ToolCall, ToolCallId, ToolImage,
    ToolName, UnixMillis, UserTurn,
};

fn ready<F: Future>(future: F) -> F::Output {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut future = Box::pin(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut Context::from_waker(noop_waker_ref())) {
            return value;
        }
        assert!(Instant::now() < deadline, "adapter operation exceeded10seconds");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn selected(sessions: Arc<MemoryPrivateDir>) -> SelectedStore {
    let root = SessionsRoot::over(PrivateStore::new(sessions), "/fixture/sessions", OpenMode::Writable);
    let preferences = DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap());
    let native = SessionStore::new(
        root,
        WorkspaceRoot::new("/workspace").unwrap(),
        Arc::new(AdmittedSettings(preferences)),
    );
    let clock = FixedClock::new();
    SelectedStore::Canonical(CanonicalStore {
        native: NativeEmbedSessionStore::new(
            native,
            Arc::new(clock.clone()),
            Arc::new(FixedTimer::on(clock)),
            CancelToken::new(),
            Arc::new(Tracer::disabled()),
        ),
        initial: Rc::new(RefCell::new(None)),
        owner: Rc::new(Mutex::new(CanonicalOwner::default())),
    })
}

fn state() -> DurableSessionState {
    let mut state = DurableSessionState::new(
        SessionId::new("sdk-typed-roundtrip").unwrap(),
        WorkspaceRoot::new("/workspace").unwrap(),
        UnixMillis::new(10),
        DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
    );
    let call = ToolCall::local(
        ToolCallId::new("image-read").unwrap(),
        ToolName::new("read_file").unwrap(),
        r#"{"path":"example.png"}"#.to_owned(),
    );
    let mut result = PersistedToolResult::new(
        call.id.clone(),
        call.name.clone(),
        PersistedToolStatus::Success,
        "image attached",
    );
    result.created_at = Some(UnixMillis::new(11));
    result.memory = result
        .memory
        .covering(ReadCoverage::FileShown)
        .observing(ToolResultObservations {
            coverage: Some(ReadCoverage::FileShown),
            ..ToolResultObservations::default()
        });
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("Read example.png"), "Read complete.");
    turn.execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![call], vec![result]));
    state.history = DurableHistory::restored(vec![HistoryTurn::from(turn)], 0).unwrap();
    state
}

fn snapshot(directory: &MemoryPrivateDir) -> BTreeMap<String, Vec<u8>> {
    fn walk(directory: &MemoryPrivateDir, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        for name in directory.names() {
            let path = format!("{prefix}{name}");
            if let Some(child) = directory.dir(&name) {
                out.insert(format!("{path}/"), Vec::new());
                walk(child.as_ref(), &format!("{path}/"), out);
            } else {
                out.insert(path, directory.read(&name).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(directory, "", &mut out);
    out
}

#[test]
fn canonical_adapter_never_publishes_a_silently_stripped_typed_result() {
    let sessions = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let store = selected(sessions.clone());
    let original = state();
    let mut encoded = String::new();
    encode_state(&mut encoded, &original).unwrap();
    assert_eq!(decode_state(&encoded, DecodeLimits::default()).unwrap(), original);
    let revision = ready(store.commit(&original, None)).unwrap();
    let loaded = ready(store.load(&original.id)).unwrap().unwrap();
    assert_eq!(
        loaded.state, original,
        "real native positive control preserves exact typed history"
    );
    assert_eq!(loaded.revision, revision);

    let mut replacement = original.clone();
    replacement.updated_at = UnixMillis::new(20);
    let memory = &mut replacement.history.turns_mut()[0].execution_mut().unwrap().tool_steps[0].tool_results[0].memory;
    *memory = memory.clone().carrying(vec![ToolImage {
        mime_type: "image/png".to_owned(),
        data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
            .to_owned(),
    }]);
    let before = snapshot(sessions.as_ref());
    match ready(store.commit(&replacement, Some(&revision))) {
        Ok(updated) => {
            assert_ne!(updated, revision);
            let loaded = ready(store.load(&original.id)).unwrap().unwrap();
            assert_eq!(
                loaded.state, replacement,
                "successful native publication must preserve every typed result field"
            );
            assert_eq!(loaded.revision, updated);
        }
        Err(StoreError::InvalidDurableState) => {
            assert_eq!(
                snapshot(sessions.as_ref()),
                before,
                "an unsupported state is refused before any native mutation"
            );
            let loaded = ready(store.load(&original.id)).unwrap().unwrap();
            assert_eq!(loaded.state, original);
            assert_eq!(loaded.revision, revision);
        }
        other => panic!("unexpected canonical result for a bounded typed replacement: {other:?}"),
    }
}
