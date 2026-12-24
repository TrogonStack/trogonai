use std::sync::atomic::AtomicBool;

use crate::env::MapEnvironment;

use super::*;
use trogonai_harness_types::{TurnId, TurnSource};

struct FixedClock(u64);

impl Clock for FixedClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(self.0)
    }

    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
}

struct ExplodingMessage;

impl fmt::Display for ExplodingMessage {
    fn fmt(&self, _formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        panic!("a message for an unrecorded scope must never be formatted");
    }
}

fn tracer_at(millis: u64) -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::new(Arc::new(FixedClock(millis))).with_sink(sink.clone());
    (tracer, sink)
}

#[test]
fn a_line_carries_the_time_the_scope_and_the_message() {
    let (tracer, sink) = tracer_at(1_700_000_000_000);
    trace_log!(tracer, "test", "hello {}", 42);
    assert_eq!(sink.written(), "1700000000000 [test] hello 42\n");
}

#[test]
fn an_event_names_only_the_ids_it_was_given() {
    let (tracer, sink) = tracer_at(5);
    let turn = NonZeroU64::new(7).expect("a turn id");
    let step = NonZeroU64::new(11).expect("a step id");
    trace_event!(
        tracer,
        "tool",
        "execution_start",
        TraceContext::new().with_turn(turn).with_step(step),
        "name={}",
        "read_file"
    );
    trace_event!(tracer, "tool", "execution_end", TraceContext::new());
    assert_eq!(
        sink.written(),
        "5 [tool] event=execution_start turn_id=7 step_id=11 name=read_file\n\
             5 [tool] event=execution_end\n",
    );
}

#[test]
fn an_event_orders_its_ids_the_way_the_contract_does() {
    let (tracer, sink) = tracer_at(0);
    let id = NonZeroU64::new(3).expect("an id");
    trace_event!(
        tracer,
        "subagent",
        "spawned",
        TraceContext::new().with_subagent(id).with_step(id).with_turn(id)
    );
    assert_eq!(
        sink.written(),
        "0 [subagent] event=spawned turn_id=3 step_id=3 subagent_id=3\n",
    );
}

#[test]
fn a_filtered_scope_is_not_recorded_and_its_message_is_not_even_built() {
    let (tracer, sink) = tracer_at(0);
    let tracer = tracer.with_scopes(ScopeFilter::configured(Some("agent, tool")));
    trace_log!(tracer, "agent", "human line");
    trace_log!(tracer, "worker", "{}", ExplodingMessage);
    trace_event!(
        tracer,
        "worker",
        "filtered",
        TraceContext::new(),
        "{}",
        ExplodingMessage
    );
    assert_eq!(sink.written(), "0 [agent] human line\n");
}

#[test]
fn a_tracer_with_no_destination_records_nothing_and_builds_nothing() {
    let tracer = Tracer::disabled();
    assert!(!tracer.enabled());
    assert!(!tracer.scope_enabled("agent"));
    trace_log!(tracer, "agent", "{}", ExplodingMessage);
    tracer.log("agent", "also nothing");
    assert_eq!(tracer.log_path(), None);
}

#[test]
fn a_line_reaches_every_destination_that_was_added() {
    let first = Arc::new(CapturingTraceSink::new());
    let second = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::new(Arc::new(FixedClock(1)))
        .with_sink(first.clone())
        .with_sink(second.clone());
    tracer.log("test", "both");
    assert_eq!(first.written(), "1 [test] both\n");
    assert_eq!(second.written(), first.written());
}

#[test]
fn a_kept_turn_is_durable_and_is_never_numbered_again() {
    let tracer = Tracer::disabled();
    let kept = NonZeroU64::new(3).unwrap();
    tracer.keep_turn(kept);
    assert_eq!(tracer.turn_source(TurnId::new(3)), TurnSource::Durable);
    assert_eq!(tracer.turn_source(TurnId::new(2)), TurnSource::Process);
    let numbered: Vec<u64> = (0..5).map(|_| tracer.next_turn().get()).collect();
    assert_eq!(numbered, [1, 2, 4, 5, 6], "the kept number is skipped");
}

#[test]
fn turn_and_step_ids_start_at_one_and_never_repeat() {
    let tracer = Tracer::disabled();
    assert_eq!(tracer.next_turn().get(), 1);
    assert_eq!(tracer.next_turn().get(), 2);
    assert_eq!(tracer.next_step().get(), 1);
    assert_eq!(tracer.next_step().get(), 2);
    assert_eq!(tracer.next_subagent().get(), 1);
    assert_eq!(tracer.next_subagent().get(), 2);
    assert_eq!(
        Tracer::disabled().next_turn().get(),
        1,
        "a second tracer counts from the start rather than sharing a global",
    );
}

#[test]
fn a_trace_line_escapes_control_bytes_and_caps_its_length() {
    let (tracer, sink) = tracer_at(0);
    tracer.log("test", "hello\x00world");
    assert_eq!(sink.written(), "0 [test] hello\\x00world\n");

    let (tracer, sink) = tracer_at(0);
    let body = "a".repeat(MAX_TRACE_LINE_BYTES);
    tracer.log("test", &body);
    let written = sink.written();
    assert!(
        written.ends_with("...\n"),
        "an oversized trace line retains its truncation marker"
    );
    assert!(written.len() <= MAX_TRACE_LINE_BYTES + 32);
}

#[test]
fn a_log_file_that_cannot_be_opened_leaves_the_stderr_trace_working() {
    let options = TraceOptions::new()
        .with_stderr(true)
        .with_log_path("/tmp/unwritable/trace.log");
    let asked = AtomicBool::new(false);
    let tracer = Tracer::from_options(Arc::new(FixedClock(0)), &options, |path| {
        asked.store(true, Ordering::SeqCst);
        assert_eq!(path, Path::new("/tmp/unwritable/trace.log"));
        None
    });
    assert!(asked.load(Ordering::SeqCst));
    assert!(tracer.enabled(), "the destination that worked is still a destination");
    assert_eq!(tracer.log_path(), None, "nothing was opened, so nothing to report");
}

#[test]
fn an_opened_log_is_the_destination_and_is_reported_as_the_path() {
    let sink = Arc::new(CapturingTraceSink::new());
    let options = TraceOptions::new().with_log_path("/tmp/workspace/trace.log");
    let opened = sink.clone();
    let tracer = Tracer::from_options(Arc::new(FixedClock(2)), &options, move |_| {
        Some(opened as Arc<dyn TraceSink>)
    });
    assert_eq!(tracer.log_path(), Some(Path::new("/tmp/workspace/trace.log")));
    tracer.log("test", "written");
    assert_eq!(sink.written(), "2 [test] written\n");
}

#[test]
fn an_environment_that_asks_for_nothing_leaves_tracing_off() {
    let tracer = Tracer::from_environment(
        Arc::new(FixedClock(0)),
        &MapEnvironment::new(),
        Path::new("/tmp/workspace"),
        |_| panic!("no log should be opened"),
    );
    assert!(!tracer.enabled());
}

#[test]
fn a_trace_path_that_names_nothing_takes_the_stderr_trace_down_with_it() {
    let tracer = Tracer::from_environment(
        Arc::new(FixedClock(0)),
        &MapEnvironment::new()
            .with(TRACE_LOG_VAR, " \t")
            .with(TRACE_STDERR_VAR, "1"),
        Path::new("/tmp/workspace"),
        |_| panic!("no log should be opened"),
    );
    assert!(
        !tracer.enabled(),
        "reproduced from configureFromEnv, which discards the error and configures nothing",
    );
}

#[test]
fn a_clock_set_before_the_epoch_stamps_a_negative_time() {
    struct BeforeEpoch;

    impl Clock for BeforeEpoch {
        fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH - Duration::from_millis(1_500)
        }

        fn elapsed(&self) -> Duration {
            Duration::ZERO
        }
    }

    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::new(Arc::new(BeforeEpoch)).with_sink(sink.clone());
    tracer.log("test", "early");
    assert_eq!(sink.written(), "-1500 [test] early\n");
}
