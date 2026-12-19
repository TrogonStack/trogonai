//! The diagnostic trace.

mod options;
mod preview;
mod sink;

use std::fmt::{self, Write as _};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::clock::Clock;
use crate::env::Environment;

pub use options::{
    InvalidTracePathError, ScopeFilter, TRACE_LOG_VAR, TRACE_SCOPES_VAR, TRACE_STDERR_VAR, TRACE_VAR, TraceOptions,
};
pub use preview::{
    TERMINAL_PREVIEW_SOURCE_BYTES, keyless_json_preview, keyless_value_preview, preview, redacted_json_preview,
    terminal_preview,
};
pub use sink::{CapturingTraceSink, LogRotation, StderrTraceSink, TraceSink};

mod constants;
use constants::MAX_TRACE_LINE_BYTES;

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
    durable_turns: Mutex<std::collections::HashSet<NonZeroU64>>,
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
            durable_turns: Mutex::default(),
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
    /// Nothing about this counter needs a platform. The counter starts over with the process, so
    /// a turn that runs tools takes its number from [`Self::next_process_turn`], which says so.
    ///
    /// A number [`Self::keep_turn`] named is never handed out.
    pub fn next_turn(&self) -> NonZeroU64 {
        loop {
            let turn = next_id(&self.turns);
            if !self.holds_durable(turn) {
                return turn;
            }
        }
    }

    /// Records that `turn` is a turn from an earlier process that this one runs again, such as
    /// a recovery checkpoint's, so it keeps its number across a restart.
    ///
    /// [`Self::next_turn`] skips it, or a second turn in this process would share its keys, and
    /// [`Self::turn_source`] says it is durable.
    pub fn keep_turn(&self, turn: NonZeroU64) {
        self.durable_turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(turn);
    }

    /// Where `turn` got its number: [`Self::keep_turn`] named it, or this process's counter did.
    #[must_use]
    pub fn turn_source(&self, turn: trogonai_harness_types::TurnId) -> trogonai_harness_types::TurnSource {
        match NonZeroU64::new(turn.get()) {
            Some(turn) if self.holds_durable(turn) => trogonai_harness_types::TurnSource::Durable,
            _ => trogonai_harness_types::TurnSource::Process,
        }
    }

    fn holds_durable(&self, turn: NonZeroU64) -> bool {
        self.durable_turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&turn)
    }

    /// The next turn, numbered by this process alone.
    ///
    /// A restart that keeps the session id starts the count again, so the turn is marked as one
    /// whose number a call's idempotency key cannot rely on.
    pub fn next_process_turn(&self) -> trogonai_harness_types::SourcedTurn {
        trogonai_harness_types::SourcedTurn::process(trogonai_harness_types::TurnId::new(self.next_turn().get()))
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
mod tests;
