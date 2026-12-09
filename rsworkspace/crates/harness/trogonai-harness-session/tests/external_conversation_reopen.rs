//! Discovery must recognize the format emitted for durable external data.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode};
use trogonai_harness_session::conversation_storage::{has_conversation_metadata, load_conversation_state_if_present};
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::event_log::{Event, HistoryTurnCommitted};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::native_writable::NativeWritableSession;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::external_observation::{ExternalObservation, PersistedExternalObservation};
use trogonai_harness_types::{AssistantHistoryTurn, HistoryTurn, ModelId, SessionId, UnixMillis, UserTurn};

struct Counter(AtomicU8);

impl Entropy for Counter {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0.fetch_add(1, Ordering::Relaxed));
    }
}

#[test]
fn an_acknowledged_external_data_turn_is_discovered_and_restored_by_a_fresh_native_reader() {
    block_on(async {
        for with_data in [false, true] {
            let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
            let root = SessionsRoot::from_home(home.as_ref(), "/home/fixture", OpenMode::Writable)
                .await
                .unwrap();
            let fixed = FixedClock::new();
            let timer = FixedTimer::on(fixed.clone());
            let clock: Arc<dyn Clock> = Arc::new(fixed);
            let entropy = Counter(AtomicU8::new(1));
            let cancel = CancelToken::new();
            let tracer = Arc::new(trogonai_harness_host::trace::Tracer::disabled());
            let host = SessionHost {
                clock: &clock,
                timer: &timer,
                entropy: &entropy,
                cancel: &cancel,
                tracer: &tracer,
            };
            let id = SessionId::new("external-data-reopen").unwrap();
            let state = DurableSessionState::new(
                id.clone(),
                WorkspaceRoot::new("/workspace").unwrap(),
                UnixMillis::new(0),
                DurableSessionPreferences::new(ModelId::new("rust/fixture1").unwrap()),
            );
            let options = Options::default();
            let loaded = root.start_conversation_session(state, &options, &host).await.unwrap();
            let mut native = NativeWritableSession::from_conversation(loaded);
            let mut turn = AssistantHistoryTurn::new(UserTurn::new("inspect"), "done");
            if with_data {
                turn.execution.external_observations.push(PersistedExternalObservation {
                    after_tool_steps: 0,
                    observation: ExternalObservation {
                        producer: "producer".into(),
                        subscription: "watch".into(),
                        generation: 1,
                        delivery: "event".into(),
                        position: 1,
                        text: "retained external data".into(),
                    },
                });
            }
            let original = HistoryTurn::Assistant(Box::new(turn));
            native
                .append_event(
                    Event::HistoryTurnCommitted(HistoryTurnCommitted {
                        conversation_language: Default::default(),
                        total_input_tokens: 0,
                        total_output_tokens: 0,
                        work_id: None,
                        turn: original.clone(),
                    }),
                    UnixMillis::new(0),
                    FailedTailDisposition::RollbackBeforeAdapterContinue,
                    &options,
                    &host,
                )
                .await
                .expect("the original turn is acknowledged by the real public writer");
            let store = native.store().clone();
            drop(native);
            assert!(
                has_conversation_metadata(&store).await.unwrap(),
                "an acknowledged format must remain discoverable: with_data={with_data}"
            );
            let reopened = load_conversation_state_if_present(&store, &id)
                .await
                .unwrap()
                .expect("acknowledged conversation cannot disappear on reopen");
            assert_eq!(reopened.history.turns(), [original]);
        }
    });
}
