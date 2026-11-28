//! Running a short program the model wrote, with no authority of its own.
//!
//! Code mode lets the model chain MCP tool calls inside one program and return
//! only what it kept, so intermediate results never reach its context. The
//! sandbox that runs the program is a host capability because executing it is
//! I/O the core must not name: the native host embeds a WebAssembly engine,
//! and a WebAssembly host fills the same slot from outside.
//!
//! The sandbox never calls a tool or reads the catalogue. When the program
//! asks for a tool call, or asks what tools exist, the run pauses and hands
//! the request back as a [`PendingRequest`]; the core answers it under the turn's
//! own policy. The only way past a
//! pending call is to answer it or drop it, so a run cannot be left half way
//! through a call it was promised an answer to, and a sandbox cannot answer its
//! own approval.

use std::fmt;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;

use crate::cancel::CancelToken;

/// The bounds one program runs under.
///
/// Each one stops a different failure: fuel a tight loop, memory an
/// allocation bomb, the deadline a program that waits on slow calls. None of
/// them may be zero, because a zero limit would refuse every program and look
/// like an engine fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptLimits {
    deadline: Duration,
    fuel: u64,
    memory_bytes: usize,
}

impl ScriptLimits {
    /// The limits, or the name of the first one that is zero.
    ///
    /// # Errors
    ///
    /// Returns [`ZeroLimit`] when any limit is zero.
    pub fn new(deadline: Duration, fuel: u64, memory_bytes: usize) -> Result<Self, ZeroLimit> {
        if deadline.is_zero() {
            return Err(ZeroLimit("deadline"));
        }
        if fuel == 0 {
            return Err(ZeroLimit("fuel"));
        }
        if memory_bytes == 0 {
            return Err(ZeroLimit("memory"));
        }
        Ok(Self {
            deadline,
            fuel,
            memory_bytes,
        })
    }

    /// Wall-clock time for the whole run, including time spent waiting on
    /// the calls it makes.
    #[must_use]
    pub fn deadline(&self) -> Duration {
        self.deadline
    }

    /// Instructions the engine may execute before the run is stopped.
    #[must_use]
    pub fn fuel(&self) -> u64 {
        self.fuel
    }

    /// Bytes of memory the program may hold.
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.memory_bytes
    }
}

impl Default for ScriptLimits {
    /// One minute, enough fuel for heavy filtering of a large result, and
    /// 64 MiB of memory.
    fn default() -> Self {
        Self {
            deadline: Duration::from_secs(60),
            fuel: 20_000_000_000,
            memory_bytes: 64 << 20,
        }
    }
}

/// A limit given as zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the script {0} limit must not be zero")]
pub struct ZeroLimit(&'static str);

/// What a run reads from outside its program: the time and its randomness.
///
/// A sandbox gives the program this time for the whole run and seeds its
/// randomness with this seed, so the same program given the same answers and
/// the same inputs makes the same calls in the same order. That is what lets a
/// run be replayed from its recorded answers instead of resumed from a
/// snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptInputs {
    started_at: SystemTime,
    seed: u64,
}

impl ScriptInputs {
    /// A run that reads `started_at` as the time and draws from `seed`.
    #[must_use]
    pub fn new(started_at: SystemTime, seed: u64) -> Self {
        Self { started_at, seed }
    }

    /// A run started at `started_at` whose seed is derived from `identity`.
    ///
    /// Derive it from something the run is replayed under, such as the id of
    /// the call that started it, so a replay draws the same values without the
    /// seed being stored.
    #[must_use]
    pub fn derived(started_at: SystemTime, identity: &str) -> Self {
        Self::new(started_at, fnv1a(identity.as_bytes()))
    }

    /// The time the program reads, for the whole run.
    #[must_use]
    pub fn started_at(&self) -> SystemTime {
        self.started_at
    }

    /// The seed of the program's randomness.
    #[must_use]
    pub fn seed(&self) -> u64 {
        self.seed
    }
}

/// FNV-1a over `bytes`: a stable, dependency-free spread of an identity into
/// a seed. Not for anything an adversary could exploit; a seed only has to be
/// the same each time and differ between runs.
fn fnv1a(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    bytes
        .iter()
        .fold(OFFSET, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(PRIME))
}

/// What the program asks the core to call, exactly as it asked.
///
/// The name is not checked here. Whether it names a tool the program may
/// reach is the core's decision, and a sandbox that filtered names would be a
/// second policy that could disagree with the first.
#[derive(Clone, PartialEq, Eq)]
pub struct ToolRequest {
    name: String,
    arguments_json: String,
}

impl ToolRequest {
    /// A request for `name` with `arguments_json` as its arguments.
    #[must_use]
    pub fn new(name: impl Into<String>, arguments_json: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            arguments_json: arguments_json.into(),
        }
    }

    /// The tool the program named.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The arguments, serialized as JSON by the program.
    #[must_use]
    pub fn arguments_json(&self) -> &str {
        &self.arguments_json
    }
}

impl fmt::Debug for ToolRequest {
    /// Arguments can carry anything the model put in them, so only their size
    /// is shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolRequest")
            .field("name", &self.name)
            .field("arguments_bytes", &self.arguments_json.len())
            .finish()
    }
}

/// How much a catalogue search tells the program about each tool it finds.
///
/// Most programs need only names and one-line descriptions, which are cheap;
/// schemas are for the few tools a program is about to call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchDetail {
    /// Names only.
    Name,
    /// Names, servers and descriptions.
    #[default]
    Description,
    /// Everything, including each tool's input schema.
    Schema,
}

/// A program's search of the MCP tool catalogue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolSearch {
    /// The words to match. Empty with a server lists that server's tools.
    pub query: String,
    /// When set, only this server's tools are considered.
    pub server: Option<String>,
    /// How many matches to return. Zero means the core's default.
    pub limit: u32,
    /// How much to say about each match.
    pub detail: SearchDetail,
}

/// What a paused program asked the core for.
///
/// Discovery answers are data for the program, never shown to the model, so a
/// program can browse a large catalogue without costing the model's context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptRequest {
    /// Run one tool.
    CallTool(ToolRequest),
    /// List the MCP servers the program can reach.
    ListServers,
    /// Search the MCP tool catalogue.
    SearchTools(ToolSearch),
    /// Describe one tool, with its input schema.
    DescribeTool(String),
}

/// The core's answer to one [`ScriptRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolAnswer {
    /// The request was answered; this is the answer as JSON.
    Value(String),
    /// The request was refused or failed; the program sees this as a thrown
    /// error it can catch.
    Refused(String),
}

/// How a program ended without returning.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ScriptStop {
    /// The program threw, or did not parse; the text is the engine's message.
    #[error("the script failed: {0}")]
    Threw(String),
    /// It ran out of fuel.
    #[error("the script used its whole instruction budget")]
    OutOfFuel,
    /// It tried to hold more memory than its limit.
    #[error("the script ran out of memory")]
    OutOfMemory,
    /// It ran past its deadline.
    #[error("the script ran past its deadline")]
    DeadlineExceeded,
    /// The turn was cancelled while it ran.
    #[error("the script was cancelled")]
    Cancelled,
    /// Its result was not a JSON value the core can read.
    #[error("the script returned something that is not JSON")]
    InvalidResult,
    /// The engine itself failed, independent of the program.
    #[error("the script engine failed: {0}")]
    Engine(String),
}

/// What a program wrote with `console.log`, `console.warn` and
/// `console.error`, as the model will read it.
///
/// Models print to check their work whether or not they were asked to, so a
/// sandbox captures it rather than failing the call. It is bounded here, not
/// only in the engine, because the bound is the host's: an engine that wrote
/// more is cut to [`ScriptConsole::MAX_BYTES`] with the notice
/// [`ScriptConsole::TRUNCATED`], which also says the program printed more
/// than the model sees.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptConsole(String);

impl ScriptConsole {
    /// Most bytes of console text the model is shown for one run.
    pub const MAX_BYTES: usize = 4 * 1024;

    /// The line that ends console text that was cut.
    pub const TRUNCATED: &str = "[console output truncated]";

    /// `text` as written, or, when it is longer than [`Self::MAX_BYTES`], its
    /// whole lines that fit followed by the line [`Self::TRUNCATED`].
    ///
    /// The cut lands at the end of a line, because a line cut short reads as
    /// one the program printed. Only a first line longer than the bound is
    /// cut inside itself, since otherwise nothing would be shown at all.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        let mut text = text.into();
        if text.len() > Self::MAX_BYTES {
            let room = Self::MAX_BYTES - Self::TRUNCATED.len() - 1;
            let mut end = room;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let end = match text[..end].rfind('\n') {
                Some(newline) => newline + 1,
                None => end,
            };
            text.truncate(end);
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(Self::TRUNCATED);
            text.push('\n');
        }
        Self(text)
    }

    /// The console text, one line per call the program made.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the program wrote nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Where a run is after it starts or after a request is answered.
#[derive(Debug)]
pub enum ScriptStep {
    /// The program is paused until this request is answered, or deferred
    /// when the request allows it.
    Paused(PendingRequest),
    /// The program cannot go on until one of the requests it was told would
    /// be answered later is answered.
    Waiting(WaitingRun),
    /// The program returned.
    Finished {
        /// Its result as JSON.
        result: String,
        /// What it wrote to `console` on the way.
        console: ScriptConsole,
    },
    /// The program ended without a result.
    Stopped {
        /// How it ended.
        stop: ScriptStop,
        /// What it wrote to `console` before it ended, which is often why.
        console: ScriptConsole,
    },
}

impl ScriptStep {
    /// A program that returned `result` and wrote nothing to `console`.
    #[must_use]
    pub fn finished(result: impl Into<String>) -> Self {
        Self::Finished {
            result: result.into(),
            console: ScriptConsole::default(),
        }
    }

    /// A program that ended with `stop` and wrote nothing to `console`.
    ///
    /// Also how a sandbox reports a run that ended outside the program, such
    /// as a cancelled turn or a failed engine, where there is no console to
    /// keep.
    #[must_use]
    pub fn stopped(stop: ScriptStop) -> Self {
        Self::Stopped {
            stop,
            console: ScriptConsole::default(),
        }
    }
}

/// A request the core said it would answer later.
///
/// Only the run that deferred it hands one out, and answering consumes it, so
/// a request cannot be answered twice.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Deferred(u64);

impl Deferred {
    /// The `id`th request a run deferred. Sandboxes number their own.
    #[must_use]
    pub fn new(id: u64) -> Self {
        Self(id)
    }

    /// Which request this is, in the numbering of the run that deferred it.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.0
    }
}

/// A run paused on one request to the core.
///
/// Dropping it abandons the run, which is how the core stops a program that
/// went over its call budget or belongs to a cancelled turn.
pub struct PendingRequest {
    request: ScriptRequest,
    run: Paused,
}

/// Whether the request a run paused on can be answered later.
enum Paused {
    /// The program is blocked on this one answer.
    Blocked(Box<dyn PausedRun>),
    /// The program can go on while this request is answered elsewhere.
    Deferrable(Box<dyn DeferrableRun>),
}

impl PendingRequest {
    /// A pause on `request` that only an answer moves past.
    #[must_use]
    pub fn new(request: ScriptRequest, run: Box<dyn PausedRun>) -> Self {
        Self {
            request,
            run: Paused::Blocked(run),
        }
    }

    /// A pause on `request` that the core may also defer, so the program
    /// keeps running and can ask for more while this one is answered.
    #[must_use]
    pub fn deferrable(request: ScriptRequest, run: Box<dyn DeferrableRun>) -> Self {
        Self {
            request,
            run: Paused::Deferrable(run),
        }
    }

    /// What the program asked for.
    #[must_use]
    pub fn request(&self) -> &ScriptRequest {
        &self.request
    }

    /// Whether [`PendingRequest::defer`] would let the program go on.
    #[must_use]
    pub fn can_defer(&self) -> bool {
        matches!(self.run, Paused::Deferrable(_))
    }

    /// Resumes the program with `answer` and waits for its next step.
    pub async fn answer(self, answer: ToolAnswer) -> ScriptStep {
        match self.run {
            Paused::Blocked(run) => run.resume(answer).await,
            Paused::Deferrable(run) => run.resume(answer).await,
        }
    }

    /// Lets the program run on while this request is answered later, and
    /// waits for its next step.
    ///
    /// # Errors
    ///
    /// Gives the pause back unchanged when the program cannot go on without
    /// this answer; the core then answers it with [`PendingRequest::answer`].
    pub async fn defer(self) -> Result<(Deferred, ScriptStep), Self> {
        match self.run {
            Paused::Deferrable(run) => Ok(run.defer().await),
            Paused::Blocked(run) => Err(Self {
                request: self.request,
                run: Paused::Blocked(run),
            }),
        }
    }
}

impl fmt::Debug for PendingRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingRequest")
            .field("request", &self.request)
            .field("deferrable", &self.can_defer())
            .finish_non_exhaustive()
    }
}

/// A run blocked on requests the core deferred.
///
/// Dropping it abandons the run, as dropping a [`PendingRequest`] does.
pub struct WaitingRun {
    run: Box<dyn WaitingOn>,
}

impl WaitingRun {
    /// A run that `run` resumes when a deferred request is answered.
    #[must_use]
    pub fn new(run: Box<dyn WaitingOn>) -> Self {
        Self { run }
    }

    /// Answers one deferred request and waits for the program's next step.
    pub async fn answer(self, deferred: Deferred, answer: ToolAnswer) -> ScriptStep {
        self.run.answer(deferred, answer).await
    }
}

impl fmt::Debug for WaitingRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitingRun").finish_non_exhaustive()
    }
}

/// The paused half of a run, held only by a [`PendingRequest`].
#[async_trait]
pub trait PausedRun: Send {
    /// Continues the program with `answer`.
    async fn resume(self: Box<Self>, answer: ToolAnswer) -> ScriptStep;
}

/// A paused run whose request may be answered later.
#[async_trait]
pub trait DeferrableRun: PausedRun {
    /// Continues the program without an answer yet, naming the request so
    /// the core can answer it once the program is [`ScriptStep::Waiting`].
    async fn defer(self: Box<Self>) -> (Deferred, ScriptStep);
}

/// The waiting half of a run, held only by a [`WaitingRun`].
#[async_trait]
pub trait WaitingOn: Send {
    /// Answers `deferred` and continues the program.
    ///
    /// A request this run never deferred stops it with
    /// [`ScriptStop::Engine`], because the core lost track of what it owes.
    async fn answer(self: Box<Self>, deferred: Deferred, answer: ToolAnswer) -> ScriptStep;
}

/// Why a program could not start.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ScriptStartError {
    /// The engine could not be prepared on this host.
    #[error("the script engine is not available: {0}")]
    Unavailable(String),
}

/// Something that can run a model-written program.
#[async_trait]
pub trait ScriptSandbox: Send + Sync {
    /// Starts `program` and runs it to its first step.
    ///
    /// The program reads `inputs` as its clock and the seed of its
    /// randomness. `cancel` is the turn's token: a run observes it at every
    /// pause and between instructions, and stops with
    /// [`ScriptStop::Cancelled`].
    ///
    /// # Errors
    ///
    /// Returns [`ScriptStartError`] when the program cannot be started at all.
    /// A program that starts and then fails is a [`ScriptStep::Stopped`].
    async fn start(
        &self,
        program: &str,
        limits: ScriptLimits,
        inputs: ScriptInputs,
        cancel: CancelToken,
    ) -> Result<ScriptStep, ScriptStartError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_text_within_the_bound_is_kept_as_written() {
        let console = ScriptConsole::new("one\ntwo\n");
        assert_eq!(console.as_str(), "one\ntwo\n");
    }

    #[test]
    fn console_text_past_the_bound_keeps_whole_lines_and_says_so() {
        let lines: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        let console = ScriptConsole::new(lines);
        let text = console.as_str();
        assert!(text.len() <= ScriptConsole::MAX_BYTES, "{} bytes", text.len());
        let (kept, notice) = text
            .strip_suffix('\n')
            .and_then(|text| text.rsplit_once('\n'))
            .expect("a notice line after the kept lines");
        assert_eq!(notice, ScriptConsole::TRUNCATED);
        let last = kept.lines().last().expect("some lines are kept");
        assert!(last.starts_with("line ") && last[5..].parse::<u32>().is_ok(), "{last}");
    }

    #[test]
    fn a_first_line_longer_than_the_bound_is_cut_inside_itself() {
        let console = ScriptConsole::new("\u{e9}".repeat(ScriptConsole::MAX_BYTES));
        let text = console.as_str();
        assert!(text.len() <= ScriptConsole::MAX_BYTES);
        assert!(text.starts_with('\u{e9}'));
        assert!(text.ends_with(&format!("\n{}\n", ScriptConsole::TRUNCATED)));
    }

    #[test]
    fn a_derived_seed_is_the_same_for_the_same_identity_and_differs_otherwise() {
        let at = SystemTime::UNIX_EPOCH;
        assert_eq!(
            ScriptInputs::derived(at, "q-call").seed(),
            ScriptInputs::derived(at, "q-call").seed()
        );
        assert_ne!(
            ScriptInputs::derived(at, "q-call").seed(),
            ScriptInputs::derived(at, "z-call").seed()
        );
    }
}
