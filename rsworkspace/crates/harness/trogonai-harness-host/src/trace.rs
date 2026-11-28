//! The diagnostic trace.

mod options;
mod preview;
mod sink;

use std::fmt::{self, Write as _};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::clock::Clock;
use crate::env::Environment;

pub use options::{
    InvalidTracePath, ScopeFilter, TRACE_LOG_VAR, TRACE_SCOPES_VAR, TRACE_STDERR_VAR, TRACE_VAR, TraceOptions,
};
pub use preview::{
    TERMINAL_PREVIEW_SOURCE_BYTES, keyless_json_preview, keyless_value_preview, preview, redacted_json_preview,
    terminal_preview,
};
pub use sink::{CapturingTraceSink, LogRotation, StderrTraceSink, TraceSink};

/// How large one trace line may grow before it is truncated.
///
/// Matches `debug_trace.max_trace_line_bytes`.
const MAX_TRACE_LINE_BYTES: usize = 64 * 1024;

/// Which turn, step and subagent a traced event belongs to.
///
/// Absence is [`None`] here and a present id cannot be zero, which is also true of the counters
/// that hand them out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TraceContext {
    turn: Option<NonZeroU64>,
    step: Option<NonZeroU64>,
    subagent: Option<NonZeroU64>,
}

impl TraceContext {
    /// A context that names nothing.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            turn: None,
            step: None,
            subagent: None,
        }
    }

    /// Names the turn.
    #[must_use]
    pub const fn with_turn(mut self, turn: NonZeroU64) -> Self {
        self.turn = Some(turn);
        self
    }

    /// Names the step within the turn.
    #[must_use]
    pub const fn with_step(mut self, step: NonZeroU64) -> Self {
        self.step = Some(step);
        self
    }

    /// Names the subagent the work belongs to.
    #[must_use]
    pub const fn with_subagent(mut self, subagent: NonZeroU64) -> Self {
        self.subagent = Some(subagent);
        self
    }

    /// The turn, if one was named.
    #[must_use]
    pub const fn turn(self) -> Option<NonZeroU64> {
        self.turn
    }

    /// The step, if one was named.
    #[must_use]
    pub const fn step(self) -> Option<NonZeroU64> {
        self.step
    }

    /// The subagent, if one was named.
    #[must_use]
    pub const fn subagent(self) -> Option<NonZeroU64> {
        self.subagent
    }

    fn write_to(self, line: &mut String) {
        for (label, id) in [
            ("turn_id", self.turn),
            ("step_id", self.step),
            ("subagent_id", self.subagent),
        ] {
            if let Some(id) = id {
                let _ = write!(line, " {label}={id}");
            }
        }
    }
}

/// A trace, and the destinations it reaches.
pub struct Tracer {
    clock: Arc<dyn Clock>,
    sinks: Vec<Arc<dyn TraceSink>>,
    scopes: ScopeFilter,
    log_path: Option<PathBuf>,
    turns: AtomicU64,
    steps: AtomicU64,
    subagents: AtomicU64,
}

impl Tracer {
    /// A tracer that records nothing and formats nothing.
    #[must_use]
    pub fn disabled() -> Self {
        Self::new(Arc::new(FrozenClock))
    }

    /// A tracer that stamps lines from `clock` and has no destination yet.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            sinks: Vec::new(),
            scopes: ScopeFilter::Everything,
            log_path: None,
            turns: AtomicU64::new(1),
            steps: AtomicU64::new(1),
            subagents: AtomicU64::new(1),
        }
    }

    /// Restricts the trace to `scopes`.
    #[must_use]
    pub fn with_scopes(mut self, scopes: ScopeFilter) -> Self {
        self.scopes = scopes;
        self
    }

    /// Adds a destination.
    #[must_use]
    pub fn with_sink(mut self, sink: Arc<dyn TraceSink>) -> Self {
        self.sinks.push(sink);
        self
    }

    /// Records that the file destination writes to `path`, for `trogonai-agent doctor` to
    /// report and for a person to be told where to look.
    #[must_use]
    pub fn with_log_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.log_path = Some(path.into());
        self
    }

    /// The tracer `options` ask for, opening a log file through `open_log`.
    ///
    /// `open_log` receives the resolved path and answers [`None`] when it cannot
    /// serve it. Deciding *whether* to trace belongs here; opening a file
    /// belongs to a host that has one.
    ///
    /// The requested standard-error trace is lost and no later call can install it, because
    /// first-config-wins refuses to run again. A destination that fails takes only itself down
    /// here.
    #[must_use]
    pub fn from_options(
        clock: Arc<dyn Clock>,
        options: &TraceOptions,
        open_log: impl FnOnce(&Path) -> Option<Arc<dyn TraceSink>>,
    ) -> Self {
        let mut tracer = Self::new(clock).with_scopes(options.scopes().clone());
        if options.stderr() {
            tracer = tracer.with_sink(Arc::new(StderrTraceSink));
        }
        if let Some(path) = options.log_path()
            && let Some(sink) = open_log(path)
        {
            tracer = tracer.with_log_path(path).with_sink(sink);
        }
        tracer
    }

    /// The tracer the environment asks for, opening a log file through `open_log`.
    ///
    /// Reproduces `configureFromEnv`, including its silence: an `TROGONAI_AGENT_TRACE_LOG`
    /// that names no path disables tracing altogether rather than falling back
    /// to the other destinations. Call [`TraceOptions::from_environment`]
    /// directly to see the error instead.
    #[must_use]
    pub fn from_environment(
        clock: Arc<dyn Clock>,
        environment: &dyn Environment,
        workspace_root: &Path,
        open_log: impl FnOnce(&Path) -> Option<Arc<dyn TraceSink>>,
    ) -> Self {
        let Ok(options) = TraceOptions::from_environment(environment, workspace_root, clock.as_ref()) else {
            return Self::disabled();
        };
        if !options.names_a_destination() {
            return Self::disabled();
        }
        Self::from_options(clock, &options, open_log)
    }

    /// Whether anything at all is recorded.
    #[must_use]
    pub fn enabled(&self) -> bool {
        !self.sinks.is_empty()
    }

    /// Whether lines in `scope` are recorded.
    #[must_use]
    pub fn scope_enabled(&self, scope: &str) -> bool {
        self.enabled() && self.scopes.allows(scope)
    }

    /// The clock this tracer stamps lines from.
    ///
    /// A caller that measures how long a traced span took has to read the same
    /// clock the line is stamped by, or the duration it reports belongs to a
    /// different timeline than the line it sits on.
    #[must_use]
    pub fn clock(&self) -> &dyn Clock {
        self.clock.as_ref()
    }

    /// Where the trace is written, when a file destination was opened.
    #[must_use]
    pub fn log_path(&self) -> Option<&Path> {
        self.log_path.as_deref()
    }

    /// The next turn id, distinct for the life of this tracer.
    ///
    /// Nothing about this counter needs a platform.
    pub fn next_turn(&self) -> NonZeroU64 {
        next_id(&self.turns)
    }

    /// The next step id, distinct for the life of this tracer.
    ///
    pub fn next_step(&self) -> NonZeroU64 {
        next_id(&self.steps)
    }

    /// The next subagent id, distinct for the life of this tracer.
    ///
    pub fn next_subagent(&self) -> NonZeroU64 {
        next_id(&self.subagents)
    }

    /// Records `message` in `scope`.
    ///
    /// Prefer [`trace_log!`](crate::trace_log!) where the message has to be formatted: this takes a
    /// message that already exists, so building one for a scope nobody records
    /// is work nobody asked for.
    pub fn log(&self, scope: &str, message: &str) {
        if !self.scope_enabled(scope) {
            return;
        }
        self.write_log(scope, format_args!("{message}"));
    }

    /// Records a named event in `scope`, with an optional message after it.
    ///
    /// Prefer [`trace_event!`](crate::trace_event!) where the message has to be formatted.
    pub fn event(&self, scope: &str, event: &str, context: TraceContext, message: Option<&str>) {
        if !self.scope_enabled(scope) {
            return;
        }
        match message {
            Some(message) => {
                self.write_event(scope, event, context, Some(format_args!("{message}")));
            }
            None => self.write_event(scope, event, context, None),
        }
    }

    /// Assembles and records one line. The macros' entry point; call
    /// [`Self::log`] instead.
    pub fn write_log(&self, scope: &str, message: fmt::Arguments<'_>) {
        let mut line = self.begin(scope);
        let _ = line.write_fmt(message);
        self.finish(line);
    }

    /// Assembles and records one event line. The macros' entry point; call
    /// [`Self::event`] instead.
    pub fn write_event(&self, scope: &str, event: &str, context: TraceContext, message: Option<fmt::Arguments<'_>>) {
        let mut line = self.begin(scope);
        let _ = write!(line, "event={event}");
        context.write_to(&mut line);
        if let Some(message) = message {
            line.push(' ');
            let _ = line.write_fmt(message);
        }
        self.finish(line);
    }

    fn begin(&self, scope: &str) -> String {
        let mut line = String::new();
        let _ = write!(line, "{} [{scope}] ", millis_since_epoch(self.clock.as_ref()));
        line
    }

    fn finish(&self, line: String) {
        let mut safe = String::new();
        write_terminal_safe_trace_line(&mut safe, &line);
        safe.push('\n');
        for sink in &self.sinks {
            sink.write_line(&safe);
        }
    }
}

/// Escapes a trace line so control bytes cannot reach a terminal sink.
///
/// Printable ASCII passes through; everything else becomes a four-byte `\xNN` escape, and the
/// line is cut short with `...` once the encoded form would exceed [`MAX_TRACE_LINE_BYTES`].
fn write_terminal_safe_trace_line(out: &mut String, raw: &str) {
    const MARKER: &str = "...";
    for byte in raw.bytes() {
        let encoded_len = if (0x20..=0x7e).contains(&byte) { 1 } else { 4 };
        if out.len() + encoded_len + MARKER.len() > MAX_TRACE_LINE_BYTES {
            out.push_str(MARKER);
            return;
        }
        if encoded_len == 1 {
            out.push(byte as char);
        } else {
            let _ = write!(out, "\\x{byte:02x}");
        }
    }
}

impl fmt::Debug for Tracer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Tracer")
            .field("destinations", &self.sinks.len())
            .field("scopes", &self.scopes)
            .field("log_path", &self.log_path)
            .finish()
    }
}

impl Default for Tracer {
    fn default() -> Self {
        Self::disabled()
    }
}

/// Records a formatted line, formatting nothing when the scope is not recorded.
///
/// ```
/// # use std::sync::Arc;
/// # use trogonai_harness_host::trace::{CapturingTraceSink, Tracer};
/// # use trogonai_harness_host::trace_log;
/// let sink = Arc::new(CapturingTraceSink::new());
/// let tracer = Tracer::disabled().with_sink(sink.clone());
/// trace_log!(tracer, "agent", "step {} of {}", 1, 3);
/// assert!(sink.written().contains("[agent] step 1 of 3"));
/// ```
#[macro_export]
macro_rules! trace_log {
    ($tracer:expr, $scope:expr, $($argument:tt)*) => {{
        let tracer = &$tracer;
        let scope = $scope;
        if $crate::trace::Tracer::scope_enabled(tracer, scope) {
            $crate::trace::Tracer::write_log(tracer, scope, ::core::format_args!($($argument)*));
        }
    }};
}

/// Records a named event, formatting nothing when the scope is not recorded.
///
/// The context comes third, and a message after it is optional.
#[macro_export]
macro_rules! trace_event {
    ($tracer:expr, $scope:expr, $event:expr, $context:expr) => {{
        let tracer = &$tracer;
        let scope = $scope;
        if $crate::trace::Tracer::scope_enabled(tracer, scope) {
            $crate::trace::Tracer::write_event(tracer, scope, $event, $context, ::core::option::Option::None);
        }
    }};
    ($tracer:expr, $scope:expr, $event:expr, $context:expr, $($argument:tt)*) => {{
        let tracer = &$tracer;
        let scope = $scope;
        if $crate::trace::Tracer::scope_enabled(tracer, scope) {
            $crate::trace::Tracer::write_event(
                tracer,
                scope,
                $event,
                $context,
                ::core::option::Option::Some(::core::format_args!($($argument)*)),
            );
        }
    }};
}

fn next_id(counter: &AtomicU64) -> NonZeroU64 {
    NonZeroU64::new(counter.fetch_add(1, Ordering::SeqCst)).unwrap_or(NonZeroU64::MIN)
}

/// `io.milliTimestamp` is an `i64`, negative before the epoch, and a clock a
/// test drives can be set anywhere.
fn millis_since_epoch(clock: &dyn Clock) -> i64 {
    let now = clock.now();
    match now.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(since) => clamped_millis(since),
        Err(before) => -clamped_millis(before.duration()),
    }
}

fn clamped_millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The clock a disabled tracer holds, because it never stamps anything.
struct FrozenClock;

impl Clock for FrozenClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH
    }

    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use crate::env::MapEnvironment;

    use super::*;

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
}
