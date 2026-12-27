//! Running `run_script`: a model-written program whose MCP calls, and calls to
//! the built-ins that allow it, are admitted and dispatched by this turn.
//!
//! The sandbox runs the program and pauses on every call it asks for. When the
//! sandbox allows it, the call is deferred: it starts here and the program
//! runs on, so `Promise.all` over calls runs them side by side. Once the
//! program can only wait, the first call to finish is answered. Each request is
//! treated as though the model had made that call directly:
//! the MCP runtime checks the name and arguments within the turn's access,
//! and the call goes through the turn's own dispatcher, so the same permission
//! gate and output ceiling apply. A built-in runs through the path a direct
//! call takes, with the authority its approval produced. Nothing here grants a
//! program more than the turn could do, and a call that needs an approval
//! nobody can give is refused back to the program instead.
//!
//! What a program reads, the model has not read: a built-in's read goes to the
//! program alone, so it is recorded nowhere the turn asks what the model saw.
//! What a program changes is the opposite: every change is prepared, approved
//! and committed as a direct one is ([`change_call`]), named under the result
//! however the program ended ([`changes`]), and recorded before it can take
//! effect, so running the program again never makes it twice. A command is held
//! to the same rules, and runs to its end while the program waits: that wait has
//! the command's own limit, so it does not count against the program's.
//!
//! The program's result is the only thing the model sees, followed by what it
//! printed and one line naming each call it made, so a refused call is
//! visible rather than silent. The result is cut here, before the turn's
//! output ceiling cuts the whole text from the end, so what the program
//! printed and the line of calls always reach the model.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::lock::Mutex;
use serde_json::Value;
use trogonai_harness_contracts::{
    AdmittedToolInvocation, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::{
    BUILTIN_TOOL_PREFIX, CancelToken, Deferred, Host, RequestedTool, ScriptConsole, ScriptInputs, ScriptLimits,
    ScriptRequest, ScriptStep, SearchDetail, ToolAnswer, ToolRequest,
};
use trogonai_harness_mcp::runtime::{Access, DirectorySearch, DirectoryTool, DynamicToolAdmission};
use trogonai_harness_text::prefix_by_bytes;
use trogonai_harness_tooling::command_admission::{HumanApprovalProvenance, PermissionOutcome, ToolExecutionAuthority};
use trogonai_harness_tooling::mcp_registry::{CallOperation, DynamicMcpTool};
use trogonai_harness_tools::run_script::{program, script_callable};
use trogonai_harness_types::hash::{ContentHash, ContentHasher};
use trogonai_harness_types::script_tool::is_script_tool;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};

use crate::portable_journal::{
    RecordedAnswer, RecordedChange, RecordedStep, ScriptAnswer, ScriptChangeEnd, ScriptChangeStart, ScriptDivergence,
    ScriptRecord, ScriptStart,
};

use crate::runtime_deps::ToolCallValidation;
use crate::script_change::CommandLine;
use crate::script_refusal::ScriptRefusal;
use crate::step_run::CallChange;
use crate::tool_admission::same_top_level_argument_shape;
use crate::tool_contracts::NestedCallApprover;
use crate::tool_runtime::{ToolMachine, dispatch_dynamic, validate_tool_call_with_access};

mod calls;
mod change_call;
mod changes;

use calls::{Lane, OpenCalls, RunningCall};
use changes::ChangeLog;
pub use changes::ScriptChanges;
pub(crate) use changes::change_line;

use crate::constants::{
    CALLS_ALREADY_RAN, CANCELLED_AFTER_CHANGES, LOST_CALL, LSP, NO_DISCOVERY, NO_MCP_RUNTIME, NOTHING_TO_CALL,
    REFUSED_SHAPE_LIMIT, REPEATS_CHANGES, RERUN_CHANGE_UNRESOLVED, RERUN_LEFT_THE_RECORD, RERUN_READ_WENT_STALE,
    RETURNED_NOTHING, SCHEMA_HINT_BYTES, STOPPED_BEFORE_RUNNING,
};
pub use crate::constants::{DEFAULT_CALL_BUDGET, DEFAULT_LOOKUP_BUDGET};

/// A live call that finished, ready to be handed to the program.
struct Finished {
    /// How the program is told, for a call it was not waiting on alone.
    deferred: Option<Deferred>,
    ordinal: u32,
    request: ContentHash,
    call: ToolRequest,
    lane: Lane,
    answer: InnerAnswer,
}

/// What one of the program's calls came back with, and what is still to do about it.
struct InnerAnswer {
    answer: ToolAnswer,
    /// Whether it was refused for its arguments rather than for what running it found.
    invalid: bool,
    /// Whether the journal already has it, or must not: a change records its
    /// own ending, one nobody can say the ending of has none, and a call the
    /// turn was stopped before is one a rerun still has to make.
    settled: bool,
}

impl InnerAnswer {
    /// A refusal for what the call asked, which sending it again unchanged cannot fix.
    const fn invalid(reason: String) -> Self {
        Self {
            answer: ToolAnswer::Refused(reason),
            invalid: true,
            settled: false,
        }
    }

    /// A refusal for any other reason.
    const fn refused(reason: String) -> Self {
        Self {
            answer: ToolAnswer::Refused(reason),
            invalid: false,
            settled: false,
        }
    }

    /// The turn was stopped before the call could run.
    fn stopped() -> Self {
        Self {
            answer: ToolAnswer::Refused(STOPPED_BEFORE_RUNNING.to_owned()),
            invalid: false,
            settled: true,
        }
    }

    /// The answer of a change that was started.
    const fn of_change(answer: ToolAnswer) -> Self {
        Self {
            answer,
            invalid: false,
            settled: true,
        }
    }
}

impl From<ToolAnswer> for InnerAnswer {
    fn from(answer: ToolAnswer) -> Self {
        Self {
            answer,
            invalid: false,
            settled: false,
        }
    }
}

/// One tool call the program asked for.
struct AskedCall {
    /// How the program is told, for a call it is not waiting on alone.
    deferred: Option<Deferred>,
    /// The request's place among everything the program asked, from zero.
    ordinal: u32,
    request: ToolRequest,
    digest: ContentHash,
    place: CallPlace,
}

/// How a run of a program ended.
enum Ending {
    /// The program returned this.
    Returned { result: String, console: ScriptConsole },
    /// The sandbox stopped the program.
    Stopped { reason: String, console: ScriptConsole },
    /// This run was stopped here, for this reason.
    Halted(String),
    /// The turn was stopped.
    Cancelled,
}

/// Where a call stands among the calls its program asked for.
#[derive(Clone, Copy)]
struct CallPlace {
    /// How many calls the program had asked for, this one included.
    ordinal: usize,
    /// A digest of every call asked for so far, in order, this one included.
    ///
    /// It names the call in its MCP idempotency key. A rerun of the program that asks for the
    /// same calls gets the same keys, and from the first call that differs on it gets new ones,
    /// so a server never sees one key for two actions. The ordinal alone would not tell them
    /// apart.
    path: ContentHash,
}

impl CallPlace {
    /// Before the program asked for anything.
    fn start() -> Self {
        Self {
            ordinal: 0,
            path: ContentHash::of(b"trogonai.script.calls\0"),
        }
    }

    /// The place of the call asked for next, whose request digest is `request`.
    fn next(self, request: ContentHash) -> Self {
        let mut hasher = ContentHasher::new();
        hasher.update(self.path.as_bytes());
        hasher.update(request.as_bytes());
        Self {
            ordinal: self.ordinal + 1,
            path: hasher.finish(),
        }
    }
}

/// Where a code-mode program's run is recorded, so a rerun of its call after a
/// restart gives the program the same time and answers the requests it
/// already made from here instead of calling again.
///
/// Recording is best effort: a record that could not be written only means a
/// rerun goes live from that point, which is what it would do without one. The
/// exception is [`Self::change_starting`]: going live there would make a change
/// a second time, so a change that cannot be recorded is not made.
#[async_trait(?Send)]
pub trait ScriptReplayJournal {
    /// What an earlier run under `call` recorded, while the call has no result.
    async fn recorded(&self, call: &ToolCallId) -> Option<ScriptRecord>;
    /// When the run under `call` started, once `call` was answered as
    /// interrupted. A new call that repeats it reads the same time.
    async fn interrupted(&self, call: &ToolCallId) -> Option<ScriptStart> {
        let _ = call;
        None
    }
    /// The changes the run under `call` had started, once `call` was answered
    /// as interrupted. A new call that repeats it must not make them again.
    async fn interrupted_changes(&self, call: &ToolCallId) -> Vec<RecordedChange> {
        let _ = call;
        Vec::new()
    }
    /// Records that a program started under a call, reading a time.
    async fn started(&self, start: ScriptStart);
    /// Records one answer a program was given, in the order it was given.
    async fn answered(&self, answer: ScriptAnswer);
    /// Records that the program's `ordinal`th request, a call to `tool`, is
    /// about to run, before it can have done anything. A record that outlives
    /// the process then tells a call that may have executed from one that
    /// never started.
    async fn call_starting(&self, call: &ToolCallId, ordinal: u32, tool: &str) {
        let _ = (call, ordinal, tool);
    }
    /// Records that a change is about to be made, before it can take effect.
    ///
    /// # Errors
    ///
    /// [`ChangeNotRecordedError`] when a run after this one could not learn of
    /// the change. The change is then not made.
    async fn change_starting(&self, start: ScriptChangeStart) -> Result<(), ChangeNotRecordedError>;
    /// Records how a started change ended and what the program was told.
    async fn change_ended(&self, end: ScriptChangeEnd);
    /// Records that a rerun left the path of the run it repeats, so what that
    /// run was told past this point is not mistaken for this one's.
    async fn diverged(&self, divergence: ScriptDivergence) {
        let _ = divergence;
    }
}

/// A change could not be written down before it was made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ChangeNotRecordedError(String);

impl ChangeNotRecordedError {
    /// The change was not recorded, for this reason.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }
}

/// The recorded answers a rerun still has to give, in the order the first run
/// gave them, and the changes it must not make again.
struct Replay {
    queue: VecDeque<RecordedStep>,
    /// What each recorded ordinal asked, to tell a matching request from one
    /// that only sits at the same place.
    asked: HashMap<u32, ContentHash>,
    /// How many recorded answers the program was given again.
    given: u32,
    changes: Vec<RecordedChange>,
    /// The ordinals of the changes this run has asked for again.
    reached: HashSet<u32>,
    /// Calls whose answer the record holds, kept until it is that answer's
    /// turn.
    held: BTreeMap<u32, AskedCall>,
}

impl Replay {
    fn from(record: Option<ScriptRecord>) -> Self {
        let (answers, changes) = record.map_or_else(Default::default, |record| (record.answers, record.changes));
        Self {
            asked: answers.iter().map(|step| (step.ordinal, step.request)).collect(),
            queue: answers.into(),
            given: 0,
            changes,
            reached: HashSet::new(),
            held: BTreeMap::new(),
        }
    }

    fn is_active(&self) -> bool {
        !self.queue.is_empty()
    }

    /// Whether the record has an answer for the `ordinal`th request.
    fn knows(&self, ordinal: u32) -> bool {
        self.asked.contains_key(&ordinal)
    }

    /// Whether the record answers the `ordinal`th request, asked as `digest`.
    fn answers(&self, ordinal: u32, digest: ContentHash) -> bool {
        self.is_active() && self.asked.get(&ordinal) == Some(&digest)
    }

    /// The ordinal whose recorded answer is due next.
    fn next_ordinal(&self) -> Option<u32> {
        self.queue.front().map(|step| step.ordinal)
    }

    /// Whether the answer due next is `answer`.
    fn next_is(&self, answer: &ToolAnswer) -> bool {
        self.queue
            .front()
            .is_some_and(|step| from_record(step.answer.clone()) == *answer)
    }

    /// The answer due next, which the caller has checked is the one it wants.
    fn take(&mut self) -> ToolAnswer {
        self.given = self.given.saturating_add(1);
        self.queue
            .pop_front()
            .map_or_else(|| ToolAnswer::Refused(String::new()), |step| from_record(step.answer))
    }

    /// Whether the run this one repeats may have changed something. Such a run
    /// is followed or stopped, never left: going on another way could make its
    /// changes again under other requests.
    fn holds_changes(&self) -> bool {
        self.changes.iter().any(RecordedChange::may_have_taken_effect)
    }

    /// Whether a recorded change is one this run has not asked for yet.
    fn has_changes_ahead(&self) -> bool {
        self.changes
            .iter()
            .any(|change| change.may_have_taken_effect() && !self.reached.contains(&change.ordinal))
    }

    /// Meets the `ordinal`th request, asked as `digest`, with a recorded change
    /// at the same place, or says why the run cannot go on.
    fn reach_change(&mut self, ordinal: u32, digest: ContentHash) -> Result<(), &'static str> {
        let Some(change) = self.changes.iter().find(|change| change.ordinal == ordinal) else {
            return Ok(());
        };
        if change.request != digest {
            return if self.holds_changes() {
                Err(RERUN_LEFT_THE_RECORD)
            } else {
                Ok(())
            };
        }
        self.reached.insert(ordinal);
        if change.ending.is_none() {
            return Err(RERUN_CHANGE_UNRESOLVED);
        }
        Ok(())
    }

    /// The program left the recorded path; everything from here runs live.
    ///
    /// Answers with the calls held for the record, in the order the program
    /// asked for them.
    fn diverged(&mut self) -> impl Iterator<Item = AskedCall> + use<> {
        self.queue.clear();
        self.asked.clear();
        self.changes.clear();
        std::mem::take(&mut self.held).into_values()
    }
}

/// Records one answer the program was given, when the session keeps a record.
async fn record(
    recorder: Option<&dyn ScriptReplayJournal>,
    context: &ToolContext,
    ordinal: u32,
    request: ContentHash,
    answer: &ToolAnswer,
) {
    if let Some(recorder) = recorder {
        recorder
            .answered(ScriptAnswer {
                call: context.call_id.clone(),
                ordinal,
                request,
                answer: to_record(answer),
            })
            .await;
    }
}

/// A digest of exactly what a program asked, with each field length-prefixed
/// so no two different requests can spell the same bytes.
fn request_digest(request: &ScriptRequest) -> ContentHash {
    let mut hasher = ContentHasher::new();
    let mut field = |bytes: &[u8]| {
        hasher.update(&u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
        hasher.update(bytes);
    };
    match request {
        ScriptRequest::CallTool(call) => {
            field(b"call_tool");
            field(call.name().as_bytes());
            field(call.arguments_json().as_bytes());
        }
        ScriptRequest::ListServers => field(b"list_servers"),
        ScriptRequest::SearchTools(search) => {
            field(b"search_tools");
            field(search.query.as_bytes());
            field(search.server.as_deref().unwrap_or("\u{0}").as_bytes());
            field(&search.limit.to_le_bytes());
            field(match search.detail {
                SearchDetail::Name => b"name",
                SearchDetail::Description => b"description",
                SearchDetail::Schema => b"schema",
            });
        }
        ScriptRequest::DescribeTool(name) => {
            field(b"describe_tool");
            field(name.as_bytes());
        }
    }
    hasher.finish()
}

fn to_record(answer: &ToolAnswer) -> RecordedAnswer {
    match answer {
        ToolAnswer::Value(json) => RecordedAnswer::Value(json.clone()),
        ToolAnswer::Refused(reason) => RecordedAnswer::Refused(reason.clone()),
    }
}

fn from_record(answer: RecordedAnswer) -> ToolAnswer {
    match answer {
        RecordedAnswer::Value(json) => ToolAnswer::Value(json),
        RecordedAnswer::Refused(reason) => ToolAnswer::Refused(reason),
    }
}

/// `time` in milliseconds since the Unix epoch; a time before it reads as it.
fn unix_millis(time: std::time::SystemTime) -> u64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

fn from_unix_millis(millis: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + Duration::from_millis(millis)
}

/// What a program's call leaves for the turn to act on.
#[derive(Debug, Default)]
pub struct ScriptAftermath {
    /// The program's calls refused for what they asked, to count across
    /// programs.
    pub refusals: Vec<ScriptRefusal>,
    /// What the program changed.
    pub changes: ScriptChanges,
    /// The account of those changes, when the answer does not carry it: the
    /// call was dropped, or its answer thrown away, before it could.
    pub untold: Option<String>,
}

/// `run_script` bound to the turn that runs it.
///
/// The registered tool cannot run a program because a [`ToolContext`] carries
/// no dispatcher. The runtime builds this in its place for one call, holding
/// the turn's machine and access, and dispatches it through the same
/// dispatcher so the program itself is admitted like any other call. Its
/// description and argument rules are the registered tool's.
pub struct ScriptRunTool<'m, 'a> {
    registered: &'m dyn Tool,
    machine: &'m ToolMachine<'a>,
    access: Access<'m>,
    /// The turn and limits the program was admitted under, which its built-in
    /// calls run with and its MCP calls' idempotency keys name.
    invocation: Option<AdmittedToolInvocation>,
    /// The interrupted script call this one repeats, or itself; `None` when its id is enough.
    operation: Option<ToolCallId>,
    /// Held while the turn's approver judges one of the program's calls.
    /// Calls run side by side, but a person is asked one question at a time.
    approving: Mutex<()>,
    /// The program's calls refused for what they asked, for the turn to count.
    refusals: RefCell<Vec<ScriptRefusal>>,
    /// The interrupted runs of the script this call repeats, however the turn
    /// is numbered.
    repeats: Vec<ToolCallId>,
    /// What the turn was told of the interrupted script this one repeats, when
    /// that names files it changed and no journal does.
    account: Option<String>,
    /// What the program changed. Kept here rather than in the run, so it is
    /// still true when the run is dropped where it stands.
    changes: RefCell<ChangeLog>,
    /// Stops the command running now, for a program that ends without it.
    running_command: RefCell<Option<CancelToken>>,
}

impl<'m, 'a> ScriptRunTool<'m, 'a> {
    /// The registered script tool, for one call on `machine`.
    #[must_use]
    pub fn new(registered: &'m dyn Tool, machine: &'m ToolMachine<'a>, access: Access<'m>) -> Self {
        Self {
            registered,
            machine,
            access,
            invocation: None,
            operation: None,
            approving: Mutex::new(()),
            refusals: RefCell::new(Vec::new()),
            repeats: Vec::new(),
            account: None,
            changes: RefCell::default(),
            running_command: RefCell::default(),
        }
    }

    /// The same tool, running a program admitted as `invocation`.
    ///
    /// The program's calls take their ids from this call's, so they repeat
    /// across turns as it does, and the turn is what keeps their MCP
    /// idempotency keys apart. A built-in that runs only for an admitted turn,
    /// as every component-served file tool does, is refused without one.
    #[must_use]
    pub const fn admitted_as(mut self, invocation: Option<AdmittedToolInvocation>) -> Self {
        self.invocation = invocation;
        self
    }

    /// The same tool, running a program that asks for `operation`.
    ///
    /// A script repeated after an interruption then draws the interrupted run's random values,
    /// reads its start time where the journal kept it, and gives its MCP calls the interrupted
    /// run's keys, for as long as it asks for the same calls. `None` is a call that is its own
    /// operation.
    #[must_use]
    pub fn for_operation(mut self, operation: Option<CallOperation>) -> Self {
        self.operation = operation.map(|operation| operation.call);
        self
    }

    /// The same tool, for a call that repeats an interrupted script.
    ///
    /// `repeats` are that script's runs, and `account` is what the turn was told
    /// about it, when that names files it changed or commands it ran. Either way of knowing it
    /// changed something keeps this call from changing it again.
    #[must_use]
    pub fn repeating(mut self, repeats: Vec<ToolCallId>, account: Option<String>) -> Self {
        self.repeats = repeats;
        self.account = account;
        self
    }

    /// The call that first asked for what this one runs.
    fn operation<'c>(&'c self, context: &'c ToolContext) -> &'c ToolCallId {
        self.operation.as_ref().unwrap_or(&context.call_id)
    }

    /// What the call leaves for the turn besides `output`, what it answered.
    ///
    /// Asked once the call is over, however it ended.
    #[must_use]
    pub fn into_aftermath(self, output: &str) -> ScriptAftermath {
        let room = self.ceiling();
        let (changes, untold) = self.changes.into_inner().into_parts(output, room);
        ScriptAftermath {
            refusals: self.refusals.into_inner(),
            changes,
            untold,
        }
    }

    /// The most bytes the turn shows of this call's result.
    fn ceiling(&self) -> usize {
        let limit = self.machine.dispatcher.limit().max_bytes;
        self.max_result_bytes().min(limit)
    }

    /// The most result bytes a call of the program's own may answer with.
    fn max_result_bytes(&self) -> usize {
        self.invocation
            .map_or(self.machine.dispatcher.limit().max_bytes, |invocation| {
                usize::try_from(invocation.max_result_bytes.get()).unwrap_or(usize::MAX)
            })
    }

    /// Keeps the calls `ledger` saw refused for what they asked; the turn
    /// counts a repeat within one batch once.
    fn keep_refusals(&self, ledger: &Ledger) {
        self.refusals.borrow_mut().extend(
            ledger
                .refused
                .iter()
                .map(|call| ScriptRefusal::new(call.name(), call.arguments_json())),
        );
    }

    /// Whether the machine can admit and run the calls a program asks for.
    fn has_mcp_runtime(&self) -> bool {
        self.machine.admission.is_some() && self.machine.dynamic_tools.is_some()
    }

    /// The turn's built-ins a program may call. One is enough for a program to
    /// be worth running without any MCP server.
    fn callable_builtins(&self) -> impl Iterator<Item = &Arc<dyn Tool>> {
        let registry = self.machine.dispatcher.registry();
        registry.tools().filter(|tool| script_callable(tool.as_ref()))
    }

    /// Whether a rerun makes `request` again rather than trusting its record.
    ///
    /// Reading again is safe and a file may have changed since, so a recorded
    /// read is only good when the read still answers the same. `lsp` answers
    /// from the same files, and a line number that is no longer right misleads
    /// a program as much as stale contents do, so it follows the rule too.
    fn reads_again(&self, request: &ToolRequest) -> bool {
        let name = request.target().name();
        self.callable_builtins()
            .any(|tool| tool.spec().name.as_str() == name && tool.spec().risk == ToolRisk::ReadOnly)
    }

    /// Which of the program's other calls `request` may run beside.
    fn lane(&self, request: &ToolRequest) -> Lane {
        let name = request.target().name();
        let Some(tool) = self.callable_builtins().find(|tool| tool.spec().name.as_str() == name) else {
            return Lane::Free;
        };
        if tool.script_commands().is_some() {
            Lane::Command
        } else if tool.declared_file_change().is_some() {
            Lane::Change
        } else {
            Lane::Read
        }
    }

    /// Leaves the recorded path: nothing more of the record is trusted, and the
    /// calls held for it run live. Stops the run instead, for `reason`, when
    /// the run it repeats may have changed something.
    async fn leave_record<'r>(
        &'r self,
        replay: &mut Replay,
        open: &mut OpenCalls<'r>,
        context: &'r ToolContext,
        reason: &str,
    ) -> Result<(), Ending> {
        if replay.holds_changes() {
            return Err(Ending::Halted(reason.to_owned()));
        }
        if let Some(recorder) = self.machine.script_replay.filter(|_| replay.is_active()) {
            recorder
                .diverged(ScriptDivergence {
                    call: context.call_id.clone(),
                    kept: replay.given,
                })
                .await;
        }
        for call in replay.diverged() {
            open.open(self.lane(&call.request), self.live(call, context));
        }
        Ok(())
    }

    /// Runs the program and says how it ended, leaving nothing open.
    async fn run(&self, code: &str, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let mut ledger = Ledger::default();
        let mut replay = Replay::from(None);
        let mut open = OpenCalls::timed_by(context.host.clock());
        let ending = self.drive(code, context, &mut ledger, &mut replay, &mut open).await?;
        // Calls the program stopped waiting for are dropped here, which cancels
        // whatever of them was still running, except a change already begun. A
        // command that began is stopped and waited for: it could go on for as
        // long as its timeout allows with nobody left to read what it says, and
        // only its stopping makes it true that nothing of it is still running.
        let began = || {
            if let Some(command) = self.running_command.borrow().as_ref() {
                command.cancel();
            }
            self.changes.borrow().is_running()
        };
        let abandoned = open.abandon(began).await;
        ledger.abandoned = abandoned.calls + replay.held.len();
        self.changes
            .borrow_mut()
            .never_started(abandoned.changes, abandoned.commands);
        self.keep_refusals(&ledger);
        self.outcome(&ending, &ledger)
    }

    /// The program's result as the model reads it: what it returned or why it
    /// ended, what it printed, what it changed, and the calls it made.
    fn outcome(&self, ending: &Ending, ledger: &Ledger) -> Result<ToolOutcome, ToolError> {
        let mut changes = self.changes.borrow_mut();
        let nothing_printed = ScriptConsole::default();
        let (body, console, failed) = match ending {
            // A program none of whose calls ran did not do what it was for, whatever
            // it returned, and the turn counts it as the failure it is.
            Ending::Returned { result, console } => (result.as_str(), console, ledger.all_refused()),
            Ending::Stopped { reason, console } => (reason.as_str(), console, true),
            Ending::Halted(reason) => (reason.as_str(), &nothing_printed, true),
            Ending::Cancelled if changes.may_have_changed() => (CANCELLED_AFTER_CHANGES, &nothing_printed, true),
            Ending::Cancelled => return Err(ToolError::Cancelled),
        };
        let returned = matches!(ending, Ending::Returned { .. });
        let text = ledger.around(body, console, returned, &mut changes, self.ceiling());
        let mut outcome = ToolOutcome::text(text);
        for path in changes.touched() {
            outcome = outcome.touching(path.clone());
        }
        Ok(if failed { outcome.as_error() } else { outcome })
    }

    /// Why this call must not run its program: an interrupted call it repeats
    /// may have changed something, and this one would change it again.
    async fn would_repeat_changes(&self) -> Option<Ending> {
        if let Some(recorder) = self.machine.script_replay {
            let mut changes = Vec::new();
            for run in &self.repeats {
                changes.extend(recorder.interrupted_changes(run).await);
            }
            if changes.iter().any(RecordedChange::may_have_taken_effect) {
                self.changes.borrow_mut().carry_over(&changes);
                return Some(Ending::Halted(REPEATS_CHANGES.to_owned()));
            }
        }
        let account = self.account.as_ref()?;
        Some(Ending::Halted(format!("{REPEATS_CHANGES}\n\n{account}")))
    }

    async fn drive<'r>(
        &'r self,
        code: &str,
        context: &'r ToolContext,
        ledger: &mut Ledger,
        replay: &mut Replay,
        open: &mut OpenCalls<'r>,
    ) -> Result<Ending, ToolError> {
        let Some(sandbox) = context.host.script_sandbox() else {
            return Err(ToolError::Unsupported(
                self.registered.unavailable_reason(&context.host),
            ));
        };
        let recorder = self.machine.script_replay;
        let recorded = match recorder {
            Some(recorder) => recorder.recorded(&context.call_id).await,
            None => None,
        };
        if recorded.is_none()
            && let Some(ending) = self.would_repeat_changes().await
        {
            return Ok(ending);
        }
        // A rerun reads the time the first run read, under the same call or a
        // new one. A first run reads the host's time now. Either is recorded
        // before the program can read it.
        let started_at = match (&recorded, recorder) {
            (Some(record), _) => from_unix_millis(record.start.started_at_ms),
            (None, Some(recorder)) => {
                let started_at = recorder.interrupted(self.operation(context)).await.map_or_else(
                    || context.host.clock().now(),
                    |start| from_unix_millis(start.started_at_ms),
                );
                recorder
                    .started(ScriptStart {
                        call: context.call_id.clone(),
                        started_at_ms: unix_millis(started_at),
                    })
                    .await;
                started_at
            }
            (None, None) => context.host.clock().now(),
        };
        // The seed comes from the operation's call id, which a rerun keeps, so it
        // needs no record of its own.
        let inputs = ScriptInputs::derived(started_at, self.operation(context).as_ref());
        *replay = Replay::from(recorded);
        // Said whatever this run comes to: they are the script's own changes.
        self.changes.borrow_mut().carry_over(&replay.changes);
        let step = sandbox
            .start(code, ScriptLimits::default(), inputs, context.cancel.clone())
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        Ok(self
            .follow(step, context, ledger, replay, open)
            .await
            .unwrap_or_else(|ending| ending))
    }

    /// Answers everything the program asks for until it ends. An error is an
    /// ending this side decided on, not the program.
    async fn follow<'r>(
        &'r self,
        mut step: ScriptStep,
        context: &'r ToolContext,
        ledger: &mut Ledger,
        replay: &mut Replay,
        open: &mut OpenCalls<'r>,
    ) -> Result<Ending, Ending> {
        let mut asked = CallPlace::start();
        let mut next_ordinal: u32 = 0;
        loop {
            step = match step {
                ScriptStep::Finished { result, console } => return Ok(Ending::Returned { result, console }),
                ScriptStep::Stopped { stop, console } => {
                    return Ok(Ending::Stopped {
                        reason: stop.to_string(),
                        console,
                    });
                }
                ScriptStep::Waiting(waiting) => {
                    if context.cancel.is_cancelled() {
                        return Err(Ending::Cancelled);
                    }
                    if let Some(ordinal) = replay.next_ordinal() {
                        if let Some(call) = replay.held.remove(&ordinal) {
                            let (deferred, answer) = if self.reads_again(&call.request) {
                                let done = self.live(call, context).await;
                                self.read_again(&done, context, ledger, replay, open).await?;
                                (done.deferred, done.answer.answer)
                            } else {
                                let answer = replay.take();
                                ledger.replayed(&call.request, &answer);
                                self.replayed_refusal(ordinal, &call.request, &answer);
                                (call.deferred, answer)
                            };
                            let Some(deferred) = deferred else {
                                return Err(Ending::Halted(LOST_CALL.to_owned()));
                            };
                            step = waiting.answer(deferred, answer).await;
                            continue;
                        }
                        // The program waits on something other than what the
                        // record answered next: it took another path.
                        self.leave_record(replay, open, context, RERUN_LEFT_THE_RECORD).await?;
                    }
                    let Some(done) = open.next().await else {
                        return Err(Ending::Halted(LOST_CALL.to_owned()));
                    };
                    self.record_live(&done, context, ledger).await;
                    let Some(deferred) = done.deferred else {
                        return Err(Ending::Halted(LOST_CALL.to_owned()));
                    };
                    waiting
                        .not_counting(open.take_command_time())
                        .answer(deferred, done.answer.answer)
                        .await
                }
                ScriptStep::Paused(pending) => {
                    if context.cancel.is_cancelled() {
                        return Err(Ending::Cancelled);
                    }
                    let ordinal = next_ordinal;
                    next_ordinal = next_ordinal.saturating_add(1);
                    let digest = request_digest(pending.request());
                    replay
                        .reach_change(ordinal, digest)
                        .map_err(|reason| Ending::Halted(reason.to_owned()))?;
                    let answered_by_record = replay.answers(ordinal, digest);
                    if !answered_by_record && replay.is_active() && replay.knows(ordinal) {
                        self.leave_record(replay, open, context, RERUN_LEFT_THE_RECORD).await?;
                    }
                    match pending.request() {
                        ScriptRequest::CallTool(request) => {
                            let stop = (asked.ordinal >= DEFAULT_CALL_BUDGET)
                                .then(|| {
                                    format!(
                                        "the script made more than {DEFAULT_CALL_BUDGET} tool calls and was stopped"
                                    )
                                })
                                .or_else(|| ledger.refused_shape_stop(request));
                            if let Some(message) = stop {
                                return Err(Ending::Halted(message));
                            }
                            asked = asked.next(digest);
                            let request = request.clone();
                            let lane = self.lane(&request);
                            // A change the interrupted run never asked for, while
                            // one it made is still to come: this is another path,
                            // and that change could be made again along it.
                            if lane.is_change() && !answered_by_record && replay.has_changes_ahead() {
                                return Err(Ending::Halted(RERUN_LEFT_THE_RECORD.to_owned()));
                            }
                            let call = |deferred| AskedCall {
                                deferred,
                                ordinal,
                                request: request.clone(),
                                digest,
                                place: asked,
                            };
                            match pending.defer().await {
                                Ok((deferred, next)) => {
                                    let call = call(Some(deferred));
                                    if answered_by_record {
                                        replay.held.insert(ordinal, call);
                                    } else {
                                        open.open(lane, self.live(call, context));
                                    }
                                    step = next;
                                    continue;
                                }
                                Err(pending) => {
                                    // The program is blocked on this call, so
                                    // only an answer recorded next fits here.
                                    let due = answered_by_record && replay.next_ordinal() == Some(ordinal);
                                    if due && !self.reads_again(&request) {
                                        let answer = replay.take();
                                        ledger.replayed(&request, &answer);
                                        self.replayed_refusal(ordinal, &request, &answer);
                                        step = pending.answer(answer).await;
                                        continue;
                                    }
                                    if answered_by_record && !due {
                                        self.leave_record(replay, open, context, RERUN_LEFT_THE_RECORD).await?;
                                    }
                                    open.open(lane, self.live(call(None), context));
                                    let Some(done) = open.finish(ordinal).await else {
                                        return Err(Ending::Halted(LOST_CALL.to_owned()));
                                    };
                                    if due {
                                        self.read_again(&done, context, ledger, replay, open).await?;
                                    } else {
                                        self.record_live(&done, context, ledger).await;
                                    }
                                    step = pending
                                        .not_counting(open.take_command_time())
                                        .answer(done.answer.answer)
                                        .await;
                                    continue;
                                }
                            }
                        }
                        lookup => {
                            if answered_by_record && replay.next_ordinal() == Some(ordinal) {
                                ledger.lookups += 1;
                                ledger.replayed_lookups += 1;
                                let answer = replay.take();
                                pending.answer(answer).await
                            } else {
                                if answered_by_record {
                                    self.leave_record(replay, open, context, RERUN_LEFT_THE_RECORD).await?;
                                }
                                let answer = if ledger.lookups >= DEFAULT_LOOKUP_BUDGET {
                                    ToolAnswer::Refused(format!(
                                        "the script made {DEFAULT_LOOKUP_BUDGET} catalogue lookups, \
                                         which is all it may make"
                                    ))
                                } else {
                                    ledger.lookups += 1;
                                    self.lookup(lookup).await
                                };
                                record(self.machine.script_replay, context, ordinal, digest, &answer).await;
                                pending.answer(answer).await
                            }
                        }
                    }
                }
            };
        }
    }

    /// Counts a live call that finished, and records its answer.
    async fn record_live(&self, done: &Finished, context: &ToolContext, ledger: &mut Ledger) {
        ledger.record_live(&done.call, &done.answer);
        if !done.answer.settled {
            record(
                self.machine.script_replay,
                context,
                done.ordinal,
                done.request,
                &done.answer.answer,
            )
            .await;
        }
    }

    /// Holds a recorded read made again to its record: the run goes on along
    /// the record when it answers the same, and leaves it when it does not.
    async fn read_again<'r>(
        &'r self,
        done: &Finished,
        context: &'r ToolContext,
        ledger: &mut Ledger,
        replay: &mut Replay,
        open: &mut OpenCalls<'r>,
    ) -> Result<(), Ending> {
        if replay.next_is(&done.answer.answer) {
            ledger.record_live(&done.call, &done.answer);
            replay.take();
            return Ok(());
        }
        self.leave_record(replay, open, context, RERUN_READ_WENT_STALE).await?;
        self.record_live(done, context, ledger).await;
        Ok(())
    }

    /// Runs `call` against the live tools once it is polled.
    fn live<'r>(&'r self, call: AskedCall, context: &'r ToolContext) -> RunningCall<'r> {
        Box::pin(async move {
            let lane = self.lane(&call.request);
            // A change says itself when it starts, once it is approved: until
            // then nothing about it can have executed.
            if !lane.is_change() {
                self.starting(context, &call).await;
            }
            let answer = self.inner_call(&call, context).await;
            if lane.is_change() && !answer.settled {
                self.starting(context, &call).await;
            }
            Finished {
                deferred: call.deferred,
                ordinal: call.ordinal,
                request: call.digest,
                call: call.request,
                lane,
                answer,
            }
        })
    }

    /// Lists a command the interrupted run was refused, which its record holds
    /// only as a refused call.
    fn replayed_refusal(&self, ordinal: u32, request: &ToolRequest, answer: &ToolAnswer) {
        if self.lane(request) != Lane::Command || matches!(answer, ToolAnswer::Value(_)) {
            return;
        }
        let mut changes = self.changes.borrow_mut();
        if !changes.knows(ordinal)
            && let Some((tool, command)) = self.asked_command(request)
        {
            changes.refuse(ordinal, tool, command, true);
        }
    }

    /// The tool and the command of a program's call to run one, when it asks
    /// for one a program can run.
    fn asked_command(&self, request: &ToolRequest) -> Option<(ToolName, CommandLine)> {
        let name = request.target().name();
        let tool = self
            .callable_builtins()
            .find(|tool| tool.spec().name.as_str() == name)?;
        let arguments = serde_json::from_str(request.arguments_json()).ok()?;
        let command = tool.script_commands()?.script_command(&arguments).ok()?;
        Some((tool.spec().name.clone(), CommandLine::of(command.command())))
    }

    /// Records that `call` is about to run.
    async fn starting(&self, context: &ToolContext, call: &AskedCall) {
        if let Some(recorder) = self.machine.script_replay {
            recorder
                .call_starting(&context.call_id, call.ordinal, call.request.target().name())
                .await;
        }
    }

    /// Answers a catalogue lookup as JSON for the program, selecting nothing
    /// for the model.
    async fn lookup(&self, request: &ScriptRequest) -> ToolAnswer {
        let Some(directory) = self.machine.directory else {
            return ToolAnswer::Refused(NO_DISCOVERY.to_owned());
        };
        let answer = match request {
            ScriptRequest::CallTool(_) => unreachable!("tool calls are not lookups"),
            ScriptRequest::ListServers => directory.servers(self.access).await.map(|servers| {
                Value::Array(
                    servers
                        .into_iter()
                        .map(|server| {
                            serde_json::to_value(ServerEntry {
                                server: server.server,
                                description: server.description,
                                tools: server.tools,
                            })
                            .unwrap_or(Value::Null)
                        })
                        .collect(),
                )
            }),
            ScriptRequest::SearchTools(search) => directory
                .search(
                    DirectorySearch {
                        text: &search.query,
                        server: search.server.as_deref(),
                        limit: usize::try_from(search.limit).unwrap_or(usize::MAX),
                        detail: search.detail,
                    },
                    self.access,
                )
                .await
                .map(|tools| Value::Array(tools.into_iter().map(|tool| tool_json(tool, search.detail)).collect())),
            ScriptRequest::DescribeTool(name) => match directory.describe(name, self.access).await {
                Ok(Some(tool)) => Ok(tool_json(tool, SearchDetail::Schema)),
                Ok(None) => return ToolAnswer::Refused(self.unknown_tool(name).await),
                Err(error) => Err(error),
            },
        };
        match answer {
            Ok(value) => ToolAnswer::Value(value.to_string()),
            Err(error) => ToolAnswer::Refused(error.to_string()),
        }
    }

    /// Why a call's arguments were refused, with the tool's input schema when
    /// the catalogue can say, so the program can correct the call itself.
    async fn with_schema_hint(&self, name: &str, reason: String) -> String {
        let Some(directory) = self.machine.directory else {
            return reason;
        };
        match directory.describe(name, self.access).await {
            Ok(Some(DirectoryTool {
                input_schema_json: Some(schema),
                ..
            })) => format!(
                "{reason}\nIts input schema: {}",
                prefix_by_bytes(&schema, SCHEMA_HINT_BYTES)
            ),
            _ => reason,
        }
    }

    /// Why `name` cannot be called, with the reachable tools it most likely
    /// meant, so the program's next try is not another guess.
    async fn unknown_tool(&self, name: &str) -> String {
        let reason = format!("{name} is not an MCP tool this session can reach.");
        let Some(directory) = self.machine.directory else {
            return format!("{reason} Use an exact name: this host has no search to find one with.");
        };
        let nearest = trogonai_harness_mcp::runtime::nearest_tools(directory, name, self.access).await;
        if nearest.is_empty() {
            return format!("{reason} Find tools with mcp.search(words).");
        }
        format!(
            "{reason} Closest tools: {}. Use an exact name, or find others with mcp.search(words).",
            nearest.join(", ")
        )
    }

    /// Admits and runs one call the program asked for.
    async fn inner_call(&self, asked: &AskedCall, context: &ToolContext) -> InnerAnswer {
        let AskedCall { request, place, .. } = asked;
        let name = match request.target() {
            RequestedTool::Builtin(name) => return self.builtin_target(name, asked, context).await,
            RequestedTool::Named(name) => name,
        };
        let Ok(tool_name) = ToolName::new(name.to_owned()) else {
            return InnerAnswer::invalid(self.unknown_tool(name).await);
        };
        if let Some(tool) = self.machine.dispatcher.registry().get(&tool_name) {
            if !script_callable(tool.as_ref()) {
                return InnerAnswer::invalid(self.not_callable(name));
            }
            if name != LSP {
                return InnerAnswer::invalid(format!(
                    "{name} is a built-in tool, not an MCP tool; call it as {BUILTIN_TOOL_PREFIX}{name}(arguments)."
                ));
            }
            // `lsp` asks for JSON, which its own object hands the program parsed.
            return self.builtin_call(tool, asked, context, as_json).await;
        }
        if name == LSP {
            return ToolAnswer::Refused(
                "this session has no language servers configured, so lsp cannot be called.".to_owned(),
            )
            .into();
        }
        let Some(caller) = self.machine.dynamic_tools else {
            return ToolAnswer::Refused(format!("{NO_MCP_RUNTIME} {}", self.what_tools_has())).into();
        };
        let Ok(call_id) = ToolCallId::new(format!("{}:script:{}", context.call_id, place.ordinal)) else {
            return ToolAnswer::Refused("the call could not be given an id.".to_owned()).into();
        };
        let call = ToolCall::local(call_id.clone(), tool_name, request.arguments_json().to_owned());
        match validate_tool_call_with_access(self.machine, &[], &call, self.access).await {
            Ok(ToolCallValidation::Valid) => {}
            Ok(ToolCallValidation::Failure(reason)) => {
                return InnerAnswer::invalid(self.with_schema_hint(name, reason).await);
            }
            Ok(ToolCallValidation::NotRegistered) => {
                return InnerAnswer::invalid(self.unknown_tool(name).await);
            }
            Err(error) => return ToolAnswer::Refused(error.reason).into(),
        }
        let inner_context = context.for_call(call_id);
        // The turn's approver judges the program's call as it would the
        // model's own: rules, grants, then whoever the mode asks. Its yes
        // settles what the gate would otherwise only refuse for want of one.
        let answered = match self.machine.approver {
            None => false,
            Some(approver) => {
                let _one_question_at_a_time = self.approving.lock().await;
                let change = CallChange::none();
                match approve(approver, &call, &change, self.machine.admission, self.access).await {
                    Err(refusal) => return refusal.into(),
                    Ok(Approval {
                        authority: ToolExecutionAuthority::Ordinary,
                        answered,
                    }) => answered,
                    Ok(_) => return cannot_carry(name).into(),
                }
            }
        };
        let approved = answered.then(|| self.machine.dispatcher.admitting(&context.session_id, &call));
        let dispatcher = approved.as_ref().unwrap_or(self.machine.dispatcher);
        let Ok(operation) = ToolCallId::new(format!("{}:script:{}", self.operation(context), place.path)) else {
            return ToolAnswer::Refused("the call could not be given an id.".to_owned()).into();
        };
        let tool = self
            .machine
            .scope_mcp_call(
                DynamicMcpTool::new(call.name.clone(), Arc::clone(caller)),
                self.invocation.map(|invocation| invocation.turn_id),
            )
            .for_operation(Some(CallOperation {
                call: operation,
                // The program parses its answers, so none carries the note a repeat's does.
                repeats: false,
            }));
        let Some(outcome) = dispatch_dynamic(dispatcher, &call, &inner_context, tool, self.access, None).await else {
            return ToolAnswer::Refused(format!("{name} could not be dispatched.")).into();
        };
        if outcome.is_success() {
            ToolAnswer::Value(as_json(&outcome.content)).into()
        } else {
            ToolAnswer::Refused(outcome.content).into()
        }
    }
}

impl ScriptRunTool<'_, '_> {
    /// Answers `tools.<name>(arguments)` with the text a direct call shows, or
    /// says which names there are when it is not one of them.
    ///
    /// The text is not parsed: a program that reads a JSON file must get the
    /// file, as it does for every other one.
    async fn builtin_target(&self, name: &str, asked: &AskedCall, context: &ToolContext) -> InnerAnswer {
        let tool = ToolName::new(name.to_owned())
            .ok()
            .and_then(|name| self.machine.dispatcher.registry().get(&name));
        match tool {
            None if self.mcp_serves(name).await => InnerAnswer::invalid(format!(
                "{name} is an MCP tool, not a built-in one; call it with mcp.call(\"{name}\", arguments)."
            )),
            None => InnerAnswer::invalid(format!(
                "{BUILTIN_TOOL_PREFIX}{name} does not exist; {}",
                self.what_tools_has()
            )),
            Some(tool) if !script_callable(tool.as_ref()) => InnerAnswer::invalid(self.not_callable(name)),
            Some(tool) => self.builtin_call(tool, asked, context, as_text).await,
        }
    }

    /// Whether `name` is an MCP tool this program could call.
    async fn mcp_serves(&self, name: &str) -> bool {
        match self.machine.admission {
            Some(admission) => admission.has(name, self.access).await,
            None => false,
        }
    }

    /// Why a program may not call the built-in `name`.
    fn not_callable(&self, name: &str) -> String {
        if is_script_tool(name) {
            return format!("{name} is a built-in tool a script cannot call: a script cannot start another script.");
        }
        format!(
            "{name} is a built-in tool a script cannot call; {}",
            self.what_tools_has()
        )
    }

    /// The names a program can call as `tools.<name>`, among the tools this
    /// turn offers the model.
    fn what_tools_has(&self) -> String {
        let context = self.machine.context;
        let offered = self.machine.dispatcher.advertised(&context.host, context.mode);
        let names: Vec<&str> = self
            .callable_builtins()
            .map(|tool| &tool.spec().name)
            .filter(|name| name.as_str() != LSP && offered.iter().any(|spec| spec.name == **name))
            .map(ToolName::as_str)
            .collect();
        if names.is_empty() {
            "this turn has no tool a script can call through tools.".to_owned()
        } else {
            format!("tools has {}.", names.join(", "))
        }
    }
}

fn cannot_carry(name: &str) -> ToolAnswer {
    ToolAnswer::Refused(format!(
        "{name} was admitted with an authority a program's call cannot carry."
    ))
}

#[async_trait(?Send)]
impl Tool for ScriptRunTool<'_, '_> {
    fn spec(&self) -> &ToolSpec {
        self.registered.spec()
    }

    fn validate(&self, arguments: &serde_json::Value) -> Result<(), String> {
        self.registered.validate(arguments)
    }

    fn is_available(&self, host: &Host) -> bool {
        self.registered.is_available(host) && (self.has_mcp_runtime() || self.callable_builtins().next().is_some())
    }

    fn unavailable_reason(&self, host: &Host) -> String {
        if self.registered.is_available(host) {
            NOTHING_TO_CALL.to_owned()
        } else {
            self.registered.unavailable_reason(host)
        }
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let code = program(&arguments).map_err(ToolError::InvalidArguments)?;
        self.run(code, context).await
    }
}

/// Which MCP tools exist, as the session's runtime answers it, for judging a
/// program's call: the model never selected the tools a program names.
struct LiveCatalogue<'a> {
    admission: Option<&'a dyn DynamicToolAdmission>,
    access: Access<'a>,
}

#[async_trait(?Send)]
impl trogonai_harness_tooling::call_target::DynamicToolCatalog for LiveCatalogue<'_> {
    async fn is_available(&self, name: &ToolName) -> bool {
        match self.admission {
            Some(admission) => admission.has(name.as_str(), self.access).await,
            None => false,
        }
    }
}

/// What the turn's approver said yes to.
struct Approval<'a> {
    /// What the call may do.
    authority: ToolExecutionAuthority<'a>,
    /// Whether a person or the automatic review said yes. An MCP tool the model
    /// never selected is admitted without anyone answering, which is no
    /// approval: the gate alone then decides about it.
    answered: bool,
}

/// Asks the turn's approver about one of a program's calls, judging the tool
/// it names by what the live catalogue holds.
async fn approve<'a>(
    approver: NestedCallApprover<'a>,
    call: &ToolCall,
    change: &'a CallChange,
    admission: Option<&dyn DynamicToolAdmission>,
    access: Access<'_>,
) -> Result<Approval<'a>, ToolAnswer> {
    let existence = LiveCatalogue { admission, access };
    match approver
        .permission
        .decide_nested(call, change, &existence, approver.authority)
        .await
    {
        Ok(PermissionOutcome::Admitted {
            authority,
            human_approval,
            auto_review,
            ..
        }) => Ok(Approval {
            authority,
            answered: human_approval != HumanApprovalProvenance::None || auto_review.is_some(),
        }),
        Ok(PermissionOutcome::Refused {
            denial,
            tool_failure,
            feedback,
            rule,
            ..
        }) => Err(refusal(call, denial, tool_failure, feedback, rule)),
        Err(error) => Err(ToolAnswer::Refused(error.to_string())),
    }
}

/// What the program is told about a call the approver refused.
fn refusal(
    call: &ToolCall,
    denial: trogonai_harness_contracts::DenialReason,
    tool_failure: Option<String>,
    feedback: Option<String>,
    rule: Option<trogonai_harness_contracts::DenyingRule>,
) -> ToolAnswer {
    // The same body a direct call's refusal carries, and the one the
    // gate's own refusal reaches the program with.
    let mut message = tool_failure.unwrap_or_else(|| {
        trogonai_harness_contracts::PermissionDenied::new(call.name.clone(), denial)
            .with_rule(rule)
            .to_json()
    });
    if let Some(feedback) = feedback {
        let _ = write!(message, "\n\nThey said: {feedback}");
    }
    ToolAnswer::Refused(message)
}

/// A catalogue entry as a program reads it, saying as much as `detail` asks
/// for. A schema that is not JSON arrives as a string rather than failing.
fn tool_json(tool: DirectoryTool, detail: SearchDetail) -> Value {
    if detail == SearchDetail::Name {
        return serde_json::to_value(NameEntry { name: tool.name }).unwrap_or(Value::Null);
    }
    let input_schema = tool
        .input_schema_json
        .map(|schema| serde_json::from_str(&schema).unwrap_or(Value::String(schema)));
    serde_json::to_value(ToolEntry {
        name: tool.name,
        server: tool.server,
        description: tool.description,
        input_schema,
    })
    .unwrap_or(Value::Null)
}

/// A server as a program reads it in the server listing.
#[derive(serde::Serialize)]
struct ServerEntry {
    server: String,
    description: Option<String>,
    tools: usize,
}

/// A catalogue entry that carries only the tool name.
#[derive(serde::Serialize)]
struct NameEntry {
    name: String,
}

/// A catalogue entry with its server, description and, when asked for, schema.
#[derive(serde::Serialize)]
struct ToolEntry {
    name: String,
    server: String,
    description: String,
    #[serde(rename = "inputSchema", skip_serializing_if = "Option::is_none")]
    input_schema: Option<Value>,
}

/// A tool's text result as the JSON value a program reads.
///
/// MCP results usually are JSON, and a program should get structured data
/// for them; anything else arrives as a string rather than failing to parse.
fn as_json(content: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(content) {
        Ok(_) => content.to_owned(),
        Err(_) => serde_json::Value::String(content.to_owned()).to_string(),
    }
}

/// A tool's text as the JSON string a program reads, whatever the text holds.
fn as_text(content: &str) -> String {
    Value::String(content.to_owned()).to_string()
}

/// The calls one program made, in order, for the line under its result.
#[derive(Default)]
struct Ledger {
    /// Each answered call, in the order its answer reached the program.
    calls: Vec<(String, bool)>,
    lookups: usize,
    /// Calls still open when the program ended, which it never read.
    abandoned: usize,
    /// Calls answered from the journal on a rerun rather than called again.
    replayed_calls: usize,
    /// Lookups answered from the journal on a rerun.
    replayed_lookups: usize,
    /// The calls refused for what they asked rather than for what running them found.
    refused: Vec<ToolRequest>,
}

impl Ledger {
    /// A call answered from the journal: named like any other, and counted.
    fn replayed(&mut self, call: &ToolRequest, answer: &ToolAnswer) {
        self.record(call, answer);
        self.replayed_calls += 1;
    }

    fn record(&mut self, call: &ToolRequest, answer: &ToolAnswer) {
        self.calls
            .push((call.target().name().to_owned(), matches!(answer, ToolAnswer::Value(_))));
    }

    /// Whether the program made calls and every one of them was refused.
    fn all_refused(&self) -> bool {
        !self.calls.is_empty() && self.calls.iter().all(|(_, ran)| !ran)
    }

    /// A call answered live, remembered by its arguments when they were what it was refused for.
    fn record_live(&mut self, call: &ToolRequest, answer: &InnerAnswer) {
        self.record(call, &answer.answer);
        if answer.invalid {
            self.refused.push(call.clone());
        }
    }

    /// Why `call` stops the program, when calls to its tool with arguments of its shape have
    /// been refused [`REFUSED_SHAPE_LIMIT`] times already.
    ///
    /// The shape rather than the arguments, because a program looping over an invalid call
    /// changes the values and keeps what was wrong with them: the same reason the turn
    /// compares a dynamic MCP call the model repeats by shape.
    ///
    /// A refusal counts once its answer is in, so calls a program starts together are all
    /// sent before any of them can stop it; the call budget bounds those.
    fn refused_shape_stop(&self, call: &ToolRequest) -> Option<String> {
        let refusals = self
            .refused
            .iter()
            .filter(|refused| {
                refused.name() == call.name()
                    && same_top_level_argument_shape(refused.arguments_json(), call.arguments_json())
            })
            .count();
        (refusals >= REFUSED_SHAPE_LIMIT).then(|| {
            format!(
                "the script called {} with arguments shaped like ones it was refused for {refusals} times \
                 and was stopped; fix what the refusals named before calling it again",
                call.name()
            )
        })
    }

    /// `body`, what the program printed, what it changed, and the line of
    /// calls, with `body` cut so that all of it fits in `ceiling` bytes.
    ///
    /// The turn's output ceiling would otherwise cut the whole text from the
    /// end, which loses the parts that say why a result is what it is and what
    /// the program did. So `body` gives way first, with a line saying how much
    /// of it was shown, and what was printed after it. What changed is never
    /// cut for either. `body` is cut rather than refused because the calls that
    /// produced it already ran, and some may have changed something; a model
    /// that needs the rest can run a narrower program without repeating those.
    fn around(
        &self,
        body: &str,
        console: &ScriptConsole,
        returned: bool,
        changes: &mut ChangeLog,
        ceiling: usize,
    ) -> String {
        let line = self.line();
        let account = changes.tell(ceiling.saturating_sub(line.len()));
        let mut tail = String::new();
        if returned && console.is_empty() && body == "null" {
            tail.push_str(RETURNED_NOTHING);
            if !self.calls.is_empty() {
                tail.push_str(CALLS_ALREADY_RAN);
            }
        }
        if !console.is_empty() {
            tail.push_str("\n\n[console]\n");
            tail.push_str(console.as_str().trim_end_matches('\n'));
        }
        if !account.is_empty() {
            let room = ceiling.saturating_sub(account.len() + line.len());
            tail.truncate(prefix_by_bytes(&tail, room).len());
            tail.push_str(&account);
        }
        tail.push_str(&line);
        let room = ceiling.saturating_sub(tail.len());
        let mut text = if body.len() <= room {
            body.to_owned()
        } else {
            // What is kept is never longer than the whole, so a notice sized
            // with the whole's length on both sides is the longest it can be.
            let notice = |shown: usize| {
                format!(
                    "\n[result truncated: {shown} of {} bytes shown; filter, slice or summarize inside the program and return less]",
                    body.len()
                )
            };
            // With no room even for the notice, what the program did matters more.
            let kept = room
                .checked_sub(notice(body.len()).len())
                .map(|room| prefix_by_bytes(body, room));
            kept.map(|kept| format!("{kept}{}", notice(kept.len())))
                .unwrap_or_default()
        };
        text.push_str(&tail);
        text
    }

    /// The line naming every call and whether it ran, or nothing when the
    /// program made no call, no lookup, and abandoned nothing.
    fn line(&self) -> String {
        if self.calls.is_empty() && self.lookups == 0 && self.abandoned == 0 {
            return String::new();
        }
        let mut text = String::new();
        text.push_str("\n\n[run_script made ");
        if !self.calls.is_empty() {
            let _ = write!(text, "{} call", self.calls.len());
            if self.calls.len() != 1 {
                text.push('s');
            }
            text.push_str(": ");
            for (index, (name, ran)) in self.calls.iter().enumerate() {
                if index > 0 {
                    text.push_str(", ");
                }
                let _ = write!(text, "{name} {}", if *ran { "ok" } else { "refused" });
            }
            if self.lookups > 0 || self.abandoned > 0 {
                text.push_str("; ");
            }
        }
        if self.lookups > 0 {
            let _ = write!(text, "{} lookup", self.lookups);
            if self.lookups != 1 {
                text.push('s');
            }
            if self.abandoned > 0 {
                text.push_str("; ");
            }
        }
        if self.abandoned > 0 {
            let _ = write!(text, "{} call", self.abandoned);
            if self.abandoned != 1 {
                text.push('s');
            }
            text.push_str(" it stopped waiting for");
        }
        let replayed = self.replayed_calls + self.replayed_lookups;
        if replayed > 0 {
            let _ = write!(text, "; {replayed} answered from the journal");
        }
        text.push(']');
        text
    }
}
