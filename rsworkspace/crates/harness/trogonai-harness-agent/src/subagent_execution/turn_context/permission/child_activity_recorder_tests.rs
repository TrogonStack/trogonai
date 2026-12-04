use std::cell::RefCell;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Entropy, Timer};
use trogonai_harness_session::child_store::{Mode as ChildMode, SessionChildCapability};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::communication::{DeliveryPayload, Ledger, ToolActivityPhase};
use trogonai_harness_subagent::execution::presentation::LivePresentationSink;
use trogonai_harness_types::{SessionId, ToolCallId, ToolName};

use super::{CapabilityLoan, ChildActivityRecorder, OperationId, RecordActivityError, RecordedWork, SeamPhase};
use crate::worker_event::WorkerEvent;

const CHILD: &str = "child";
const ROOT: &str = "root";

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: NoEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: NoEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

#[derive(Default)]
struct Watcher {
    shown: RefCell<Vec<(String, ToolActivityPhase)>>,
}

impl LivePresentationSink<WorkerEvent> for Watcher {
    fn append_text(&self, _text: &str) {}

    fn append_tool(&self, tool_name: &ToolName, phase: ToolActivityPhase) {
        self.shown.borrow_mut().push((tool_name.as_str().to_owned(), phase));
    }

    fn append_event(&self, _event: &WorkerEvent) {}
}

fn session(id: &str) -> SessionId {
    SessionId::new(id).expect("the test names a session")
}

fn capability() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    block_on(SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        ChildMode::Writable,
    ))
    .expect("a session directory trogonai may hold")
}

fn work() -> RecordedWork {
    RecordedWork {
        child_id: session(CHILD),
        root_id: session(ROOT),
        work_id: OperationId::new("r-work").expect("the test names an operation"),
    }
}

fn call() -> ToolCallId {
    ToolCallId::new("q-call").expect("the test names a call")
}

fn tool() -> ToolName {
    ToolName::new("read").expect("the test names a tool")
}

fn refiled(capability: &mut Box<dyn super::LedgerScope>) -> Ledger {
    block_on(capability.load_optional())
        .expect("the record reads back")
        .expect("the recorder filed one")
}

#[test]
fn a_panicking_loan_returns_the_typed_resource() {
    let harness = Harness::new();
    let host = harness.host();
    let recorder = ChildActivityRecorder::new(work(), &host, capability());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _loan = CapabilityLoan::take(recorder.hold()).expect("loan");
        panic!("interrupted activity");
    }));
    assert!(result.is_err());
    block_on(recorder.try_record(&call(), &tool(), SeamPhase::Started)).expect("resource returned after unwind");
}

#[test]
fn a_report_reaches_the_record_through_the_recorders_own_hold() {
    let harness = Harness::new();
    let host = harness.host();
    let recorder = ChildActivityRecorder::new(work(), &host, capability());

    block_on(recorder.try_record(&call(), &tool(), SeamPhase::Started)).expect("the report is filed");

    let mut given_back = recorder.into_capability().expect("the hold comes back");
    let ledger = refiled(&mut given_back);
    let deliveries = ledger.deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].source_id, session(CHILD));
    assert_eq!(deliveries[0].target_id, session(ROOT));
    assert!(matches!(deliveries[0].payload, DeliveryPayload::ToolActivity(_)));
}

#[test]
fn repeating_a_report_writes_nothing_the_second_time() {
    let harness = Harness::new();
    let host = harness.host();
    let recorder = ChildActivityRecorder::new(work(), &host, capability());

    block_on(recorder.try_record(&call(), &tool(), SeamPhase::Started)).expect("the report is filed");
    block_on(recorder.try_record(&call(), &tool(), SeamPhase::Started)).expect("the repeat is not an error");

    let mut given_back = recorder.into_capability().expect("the hold comes back");
    assert_eq!(refiled(&mut given_back).deliveries().len(), 1);
}

#[test]
fn the_hold_is_back_in_its_cell_before_the_next_report_asks_for_it() {
    let harness = Harness::new();
    let host = harness.host();
    let recorder = ChildActivityRecorder::new(work(), &host, capability());

    for phase in [SeamPhase::Started, SeamPhase::Succeeded] {
        block_on(recorder.try_record(&call(), &tool(), phase)).expect("the report is filed");
    }

    let mut given_back = recorder.into_capability().expect("the hold comes back");
    assert_eq!(refiled(&mut given_back).deliveries().len(), 2);
}

#[test]
fn a_recorder_that_lost_its_hold_refuses_rather_than_writing_nowhere() {
    let harness = Harness::new();
    let host = harness.host();
    let watcher = Watcher::default();
    let recorder = ChildActivityRecorder::new(work(), &host, capability()).showing(&watcher);

    let loan = CapabilityLoan::take(recorder.hold()).expect("the hold is there to take");
    std::mem::forget(loan);

    assert_eq!(
        block_on(recorder.try_record(&call(), &tool(), SeamPhase::Started)),
        Err(RecordActivityError::ChildNotAttached)
    );
    assert_eq!(
        watcher.shown.borrow().as_slice(),
        [("read".to_owned(), ToolActivityPhase::Started)]
    );
    assert!(recorder.into_capability().is_none());
}
