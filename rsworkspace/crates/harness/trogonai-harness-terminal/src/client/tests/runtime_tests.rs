use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::{NoHostLauncher, NoPrivateListeners, Received};

use super::connect_tests::{
    FAKE_HOME, FakePrivateListeners, ScriptedConnection, host_hello_frame, open_paths, registered_roots,
};
use super::*;
use crate::protocol::CURRENT_PROTOCOL_REVISION;
use crate::result::{ActionOutcome, ActionResult, ListResult};

fn list_request() -> ActionRequest {
    ActionRequest::List(ListFilters {
        task_id: None,
        workspace_root: None,
        lifecycle: None,
        backend: None,
        owner_authority: None,
    })
}

fn negotiated() -> NegotiatedProtocol {
    NegotiatedProtocol {
        revision: CURRENT_PROTOCOL_REVISION,
        capabilities: ProtocolCapabilities::KNOWN,
    }
}

fn response_frame(correlation_id: CorrelationId) -> Vec<u8> {
    let outcome = ActionOutcome::Success(ActionResult::List(
        ListResult::new(Vec::new()).expect("an empty listing fits"),
    ));
    encode_frame(
        CURRENT_PROTOCOL_REVISION,
        ProtocolCapabilities::from_bits(0),
        Some(correlation_id),
        &MessagePayload::Response(Box::new(outcome)),
    )
    .expect("a response frame encodes")
}

/// A connection whose scripted reads run out onto a wait that never
/// resolves, so a test can race something else against a response
/// that never comes, and can see what it sent along the way.
struct PendingAfterScript {
    reads: VecDeque<Result<Vec<u8>, PrivateListenerError>>,
    sent: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl PendingAfterScript {
    fn new(reads: Vec<Result<Vec<u8>, PrivateListenerError>>, sent: Arc<Mutex<Vec<Vec<u8>>>>) -> Self {
        Self {
            reads: reads.into(),
            sent,
        }
    }
}

#[async_trait]
impl PrivateConnection for PendingAfterScript {
    async fn receive_exact(&mut self, _len: usize, _within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
        match self.reads.pop_front() {
            Some(result) => result,
            None => std::future::pending().await,
        }
    }

    async fn receive(&mut self, _within: Duration) -> Result<Received, PrivateListenerError> {
        Err(PrivateListenerError::Failed(String::from(
            "this test double never relays",
        )))
    }

    async fn respond(&mut self, bytes: &[u8]) -> Result<(), PrivateListenerError> {
        self.sent
            .lock()
            .expect("test double is not poisoned")
            .push(bytes.to_vec());
        Ok(())
    }
}

/// A timer whose every wait cancels `target`, so a caller racing
/// something against `target`'s cancellation sees it fire on the
/// very first poll, with no second thread needed to fire it from.
///
/// [`FixedTimer`]'s `sleep` never actually waits, so a token nothing
/// ever sets would spin
/// [`race_cancellable`]'s poll loop forever instead of letting it
/// see the cancellation land.
struct CancelDuringWait<'a>(&'a CancelToken);

#[async_trait]
impl Timer for CancelDuringWait<'_> {
    async fn sleep(&self, _duration: Duration) {
        self.0.cancel();
    }
}

/// A timer whose every wait never resolves, so a live answer racing
/// cancellation and stopping is the only branch that can ever win.
///
/// [`race_cancellable`] polls its cancellation branch first; with
/// [`FixedTimer`] backing it, that branch's `while
/// !cancel.is_cancelled()` loop never actually suspends, since
/// `sleep` resolves synchronously there too, so it spins forever
/// instead of giving the live answer its turn. Staying genuinely
/// pending lets that branch suspend on its first poll instead, the
/// way a real timer's `sleep` would before its deadline, so the
/// answer that is already there gets to resolve the race.
struct NeverResolves;

#[async_trait]
impl Timer for NeverResolves {
    async fn sleep(&self, _duration: Duration) {
        std::future::pending().await
    }
}

#[test]
fn next_correlation_id_counts_up_from_one_and_never_repeats() {
    let cancel = CancelToken::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::default();
    let (roots, current_process, _home) = registered_roots();
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };
    let mut runtime = Runtime::new(&host);

    let first = runtime.next_correlation_id();
    let second = runtime.next_correlation_id();

    assert_eq!(first, correlation(1));
    assert_eq!(second, correlation(2));
    assert_ne!(first, second);
}

#[test]
fn cancelled_start_keeps_its_fragmented_correlated_reply_and_bounds_an_unresponsive_host() {
    struct StartConnection<'a> {
        chunks: VecDeque<Vec<u8>>,
        sent: Vec<Vec<u8>>,
        clock: &'a FixedClock,
        cancel: &'a CancelToken,
        calls: usize,
    }
    #[async_trait]
    impl PrivateConnection for StartConnection<'_> {
        async fn receive_exact(&mut self, _len: usize, _within: Duration) -> Result<Vec<u8>, PrivateListenerError> {
            unreachable!("Start must retain partial chunks")
        }
        async fn receive(&mut self, within: Duration) -> Result<Received, PrivateListenerError> {
            self.calls += 1;
            if self.calls == 2 {
                self.cancel.cancel();
            }
            self.clock.advance(within);
            Ok(self.chunks.pop_front().map_or(Received::TimedOut, Received::Bytes))
        }
        async fn respond(&mut self, bytes: &[u8]) -> Result<(), PrivateListenerError> {
            self.sent.push(bytes.to_vec());
            Ok(())
        }
    }
    let clock = FixedClock::new();
    let cancel = CancelToken::new();
    let stop = CancelToken::new();
    let frame = response_frame(correlation(7));
    let cancel_frame = encode_frame(
        CURRENT_PROTOCOL_REVISION,
        ProtocolCapabilities::from_bits(0),
        Some(correlation(7)),
        &MessagePayload::Cancel,
    )
    .unwrap();
    let mut connection = StartConnection {
        chunks: frame.chunks(7).map(<[u8]>::to_vec).collect(),
        sent: Vec::new(),
        clock: &clock,
        cancel: &cancel,
        calls: 0,
    };
    let response = futures_executor::block_on(read_start_response(
        &mut connection,
        &cancel,
        &stop,
        &clock,
        &cancel_frame,
    ))
    .unwrap();
    assert_eq!(response.envelope().kind().correlation_id(), Some(correlation(7)));
    assert_eq!(connection.sent, vec![cancel_frame.clone()]);
    assert_eq!(
        encode_frame(
            CURRENT_PROTOCOL_REVISION,
            ProtocolCapabilities::from_bits(0),
            Some(correlation(7)),
            response.payload()
        )
        .unwrap(),
        frame
    );
    let stalled_clock = FixedClock::new();
    let mut stalled = StartConnection {
        chunks: VecDeque::new(),
        sent: Vec::new(),
        clock: &stalled_clock,
        cancel: &cancel,
        calls: 0,
    };
    let error = futures_executor::block_on(read_start_response(
        &mut stalled,
        &cancel,
        &stop,
        &stalled_clock,
        &cancel_frame,
    ))
    .unwrap_err();
    assert!(
        matches!(error, ExchangeError::Read(_)),
        "a stalled host is not fabricated cancellation settlement"
    );
    assert_eq!(stalled_clock.elapsed(), HANDSHAKE_DEADLINE);
    assert_eq!(stalled.sent, vec![cancel_frame.clone()]);
    let mut oversized = StartConnection {
        chunks: VecDeque::from([vec![0; HEADER_LEN + crate::limits::MAX_HOST_FRAME_BYTES + 1]]),
        sent: Vec::new(),
        clock: &stalled_clock,
        cancel: &cancel,
        calls: 0,
    };
    assert!(matches!(
        futures_executor::block_on(read_start_response(
            &mut oversized,
            &cancel,
            &stop,
            &stalled_clock,
            &cancel_frame,
        )),
        Err(ExchangeError::Read(_))
    ));
}

#[test]
fn exchange_connected_returns_the_hosts_response() {
    let correlation_id = correlation(1);
    let request = list_request();
    let frame = response_frame(correlation_id);
    let (header, payload) = frame.split_at(HEADER_LEN);
    let mut connection = ScriptedConnection::new(vec![Ok(header.to_vec()), Ok(payload.to_vec())]);
    let cancel = CancelToken::new();
    let stop = CancelToken::new();
    let timer = NeverResolves;

    let outcome = futures_executor::block_on(exchange_connected(
        &mut connection,
        &cancel,
        &stop,
        ExchangeTime {
            timer: &timer,
            clock: &FixedClock::new(),
        },
        correlation_id,
        &request,
        negotiated(),
    ))
    .expect("a well formed response resolves");

    assert_eq!(outcome.kind, CompletionKind::Response);
    assert_eq!(outcome.correlation_id, Some(correlation_id));
    assert!(outcome.frame.is_some());
}

#[test]
fn exchange_connected_reports_cancelled_and_sends_a_best_effort_cancel_frame_when_the_request_is_called_off_mid_wait() {
    let correlation_id = correlation(1);
    let request = list_request();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut connection = PendingAfterScript::new(Vec::new(), Arc::clone(&sent));
    let cancel = CancelToken::new();
    let stop = CancelToken::new();
    let timer = CancelDuringWait(&cancel);

    let outcome = futures_executor::block_on(exchange_connected(
        &mut connection,
        &cancel,
        &stop,
        ExchangeTime {
            timer: &timer,
            clock: &FixedClock::new(),
        },
        correlation_id,
        &request,
        negotiated(),
    ))
    .expect("a called off request still resolves, rather than erroring");

    assert_eq!(outcome.kind, CompletionKind::Cancelled);
    assert_eq!(outcome.correlation_id, Some(correlation_id));
    assert!(outcome.frame.is_none());
    assert_eq!(
        sent.lock().expect("test double is not poisoned").len(),
        2,
        "the request and a best effort cancellation were both sent"
    );
}

#[test]
fn exchange_connected_reports_stopping_and_sends_no_cancel_frame_when_the_runtime_is_stopping_mid_wait() {
    let correlation_id = correlation(1);
    let request = list_request();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut connection = PendingAfterScript::new(Vec::new(), Arc::clone(&sent));
    let cancel = CancelToken::new();
    let stop = CancelToken::new();
    stop.cancel();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock);

    let error = futures_executor::block_on(exchange_connected(
        &mut connection,
        &cancel,
        &stop,
        ExchangeTime {
            timer: &timer,
            clock: &FixedClock::new(),
        },
        correlation_id,
        &request,
        negotiated(),
    ))
    .expect_err("a stopping runtime does not resolve the exchange");

    assert!(matches!(error, ExchangeError::RuntimeStopping));
    assert_eq!(
        sent.lock().expect("test double is not poisoned").len(),
        1,
        "only the request itself was sent, with no cancel frame behind it"
    );
}

#[test]
fn exchange_connected_does_not_send_a_request_a_host_cannot_answer() {
    let correlation_id = correlation(1);
    let request = list_request();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut connection = PendingAfterScript::new(Vec::new(), Arc::clone(&sent));
    let cancel = CancelToken::new();
    let stop = CancelToken::new();
    let timer = NeverResolves;

    let outcome = futures_executor::block_on(exchange_connected(
        &mut connection,
        &cancel,
        &stop,
        ExchangeTime {
            timer: &timer,
            clock: &FixedClock::new(),
        },
        correlation_id,
        &request,
        NegotiatedProtocol {
            revision: CURRENT_PROTOCOL_REVISION,
            capabilities: ProtocolCapabilities::from_bits(0),
        },
    ))
    .expect("a host that cannot answer resolves the exchange rather than erroring");

    assert_eq!(outcome.kind, CompletionKind::Unavailable);
    assert!(outcome.is_missing_capability(ProtocolCapabilities::AUTHORITY_GENERATIONS));
    assert!(
        sent.lock().expect("test double is not poisoned").is_empty(),
        "nothing was sent to a host that could not have answered it"
    );
}

#[test]
fn exchange_reports_cancelled_before_connecting_when_the_request_was_already_called_off() {
    let host_cancel = CancelToken::new();
    let request_cancel = CancelToken::new();
    request_cancel.cancel();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::default();
    let (roots, current_process, _home) = registered_roots();
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &host_cancel,
    };
    let correlation_id = correlation(1);
    let request = list_request();

    let outcome = futures_executor::block_on(exchange(&host, &request_cancel, correlation_id, &request));

    assert_eq!(outcome.kind, CompletionKind::Cancelled);
    assert_eq!(outcome.correlation_id, Some(correlation_id));
}

#[test]
fn exchange_reports_cancelled_before_connecting_when_the_runtime_was_already_stopping() {
    let host_cancel = CancelToken::new();
    host_cancel.cancel();
    let request_cancel = CancelToken::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::default();
    let (roots, current_process, _home) = registered_roots();
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &host_cancel,
    };
    let correlation_id = correlation(1);
    let request = list_request();

    let outcome = futures_executor::block_on(exchange(&host, &request_cancel, correlation_id, &request));

    assert_eq!(outcome.kind, CompletionKind::Cancelled);
}

#[test]
fn admit_refuses_a_duplicate_correlation_id() {
    let cancel = CancelToken::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::default();
    let (roots, current_process, _home) = registered_roots();
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };
    let mut runtime = Runtime::new(&host);
    runtime
        .admit(correlation(1), list_request())
        .expect("the first admission has room");

    let error = runtime
        .admit(correlation(1), list_request())
        .expect_err("that exchange is already outstanding");

    assert_eq!(error, AdmissionError::DuplicateCorrelation);
}

#[test]
fn admit_refuses_once_the_runtime_is_stopping_and_rolls_back_the_correlation() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::default();
    let (roots, current_process, _home) = registered_roots();
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };
    let mut runtime = Runtime::new(&host);

    let error = runtime
        .admit(correlation(1), list_request())
        .expect_err("a stopping runtime takes no more requests");
    assert_eq!(error, AdmissionError::RuntimeStopping);

    let retry = runtime
        .admit(correlation(1), list_request())
        .expect_err("still stopping, but the id from the rolled back attempt is free again");
    assert_eq!(retry, AdmissionError::RuntimeStopping);
}

#[test]
fn cancelling_a_still_queued_request_completes_it_without_ever_dialing_a_connection() {
    let cancel = CancelToken::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::default();
    let (roots, current_process, _home) = registered_roots();
    let listeners = FakePrivateListeners::queued(Vec::new());
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &listeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };
    let mut runtime = Runtime::new(&host);
    let correlation_id = correlation(1);
    runtime.admit(correlation_id, list_request()).expect("room for one");

    let cancelled = runtime.cancel(correlation_id);

    assert!(cancelled, "a still queued request can be called off");
    let completion = runtime
        .take_completion()
        .expect("cancelling a queued request completes it right away");
    assert_eq!(completion.kind, CompletionKind::Cancelled);
    assert_eq!(completion.correlation_id, Some(correlation_id));
    assert_eq!(runtime.take_completion(), None);
    assert_eq!(listeners.dial_count(), 0);
}

#[test]
fn drive_answers_an_admitted_request_over_a_connection_the_host_already_agreed_a_protocol_on() {
    let cancel = CancelToken::new();
    let clock = FixedClock::new();
    let timer = NeverResolves;
    let environment = MapEnvironment::default().with("HOME", FAKE_HOME);
    let (roots, current_process, _home) = registered_roots();
    let paths = open_paths(&roots, &current_process);

    let store = PrivateStore::new(Arc::clone(paths.host_dir()));
    let held = futures_executor::block_on(store.lock(
        &host::lock_leaf_name(),
        Duration::from_secs(1),
        &clock,
        &timer,
        &cancel,
    ))
    .expect("this test holds the lock so the runtime's own attempt finds it busy");

    let correlation_id = correlation(1);
    let hello = host_hello_frame();
    let (hello_header, hello_payload) = hello.split_at(HEADER_LEN);
    let response = response_frame(correlation_id);
    let (response_header, response_payload) = response.split_at(HEADER_LEN);
    let listeners = FakePrivateListeners::queued(vec![Box::new(ScriptedConnection::new(vec![
        Ok(hello_header.to_vec()),
        Ok(hello_payload.to_vec()),
        Ok(response_header.to_vec()),
        Ok(response_payload.to_vec()),
    ]))]);
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &listeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };
    let mut runtime = Runtime::new(&host);
    runtime.admit(correlation_id, list_request()).expect("room for one");

    let completion = futures_executor::block_on(runtime.drive());

    assert_eq!(completion.kind, CompletionKind::Response);
    assert_eq!(completion.correlation_id, Some(correlation_id));
    let taken = runtime
        .take_completion_for(correlation_id)
        .expect("drive already pushed this completion for take_completion_for to find");
    assert_eq!(taken, completion);
    assert_eq!(runtime.take_completion_for(correlation_id), None);
    drop(held);
}

#[test]
fn drive_reports_disconnected_when_the_host_cannot_be_reached_at_all() {
    let cancel = CancelToken::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::default().with("HOME", FAKE_HOME);
    let (roots, current_process, _home) = registered_roots();
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };
    let mut runtime = Runtime::new(&host);
    let correlation_id = correlation(1);
    runtime.admit(correlation_id, list_request()).expect("room for one");

    let completion = futures_executor::block_on(runtime.drive());

    assert_eq!(completion.kind, CompletionKind::Disconnected);
    assert_eq!(completion.correlation_id, Some(correlation_id));
}
