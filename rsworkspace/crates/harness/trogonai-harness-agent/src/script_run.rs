//! Running `mcp_run_script`: a model-written program whose MCP calls, and
//! calls to the few read-only built-ins that allow it, are admitted and
//! dispatched by this turn.
//!
//! The sandbox runs the program and pauses on every call it asks for. When the
//! sandbox allows it, the call is deferred: it starts here and the program
//! runs on, so `Promise.all` over calls runs them side by side. Once the
//! program can only wait, the first call to finish is answered. Each request is
//! treated as though the model had made that call directly:
//! the MCP runtime checks the name and arguments within the turn's access,
//! and the call goes through the turn's own dispatcher, so the same permission
//! gate, output ceiling and read tracker apply. Nothing here grants a program
//! more than the turn could do, and a call the gate would have to ask a person
//! about is refused back to the program instead, because no prompt can be
//! answered from inside it.
//!
//! The program's result is the only thing the model sees, followed by what it
//! printed and one line naming each call it made, so a refused call is
//! visible rather than silent. The result is cut here, before the turn's
//! output ceiling cuts the whole text from the end, so what the program
//! printed and the line of calls always reach the model.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt as _;
use futures_util::lock::Mutex;
use futures_util::stream::FuturesUnordered;
use serde_json::Value;
use trogonai_harness_contracts::{Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec};
use trogonai_harness_host::{
    Deferred, Host, ScriptConsole, ScriptInputs, ScriptLimits, ScriptRequest, ScriptStep, SearchDetail, ToolAnswer,
    ToolRequest,
};
use trogonai_harness_mcp::runtime::{Access, DirectorySearch, DirectoryTool, DynamicToolAdmission};
use trogonai_harness_text::prefix_by_bytes;
use trogonai_harness_tooling::command_admission::{HumanApprovalProvenance, PermissionOutcome, ToolExecutionAuthority};
use trogonai_harness_tooling::mcp_registry::{CallOperation, DynamicMcpTool};
use trogonai_harness_tools::mcp_run_script::program;
use trogonai_harness_types::hash::{ContentHash, ContentHasher};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName, TurnId};

use crate::portable_journal::{RecordedAnswer, RecordedStep, ScriptAnswer, ScriptRecord, ScriptStart};

use crate::runtime_deps::ToolCallValidation;
use crate::script_refusal::ScriptRefusal;
use crate::step_run::CallChange;
use crate::tool_admission::same_top_level_argument_shape;
use crate::tool_runtime::{ToolMachine, dispatch_dynamic, validate_tool_call_with_access};

use crate::constants::{
    CALLS_ALREADY_RAN, LSP, NO_DISCOVERY, NO_MCP_RUNTIME, REFUSED_SHAPE_LIMIT, RETURNED_NOTHING, SCHEMA_HINT_BYTES,
};
pub use crate::constants::{DEFAULT_CALL_BUDGET, DEFAULT_LOOKUP_BUDGET};

/// A call the program is not waiting on alone: started here, answered when
/// the program can only wait.
type RunningCall<'r> = Pin<Box<dyn Future<Output = Finished> + 'r>>;

/// A live call that finished, ready to be handed to the program.
struct Finished {
    deferred: Deferred,
    ordinal: u32,
    request: ContentHash,
    call: ToolRequest,
    answer: InnerAnswer,
}

/// What one of the program's calls came back with, and whether it was refused for its
/// arguments rather than for what running it found.
struct InnerAnswer {
    answer: ToolAnswer,
    invalid: bool,
}

impl InnerAnswer {
    /// A refusal for what the call asked, which sending it again unchanged cannot fix.
    const fn invalid(reason: String) -> Self {
        Self {
            answer: ToolAnswer::Refused(reason),
            invalid: true,
        }
    }
}

impl From<ToolAnswer> for InnerAnswer {
    fn from(answer: ToolAnswer) -> Self {
        Self { answer, invalid: false }
    }
}

/// A deferred call whose answer the record holds, kept until it is that
/// answer's turn.
struct HeldCall {
    deferred: Deferred,
    request: ToolRequest,
    digest: ContentHash,
    place: CallPlace,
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
/// rerun goes live from that point, which is what it would do without one.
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
}

/// The recorded answers a rerun still has to give, in the order the first run
/// gave them.
struct Replay {
    queue: VecDeque<RecordedStep>,
    /// What each recorded ordinal asked, to tell a matching request from one
    /// that only sits at the same place.
    asked: HashMap<u32, ContentHash>,
}

impl Replay {
    fn from(record: Option<ScriptRecord>) -> Self {
        let answers = record.map(|record| record.answers).unwrap_or_default();
        Self {
            asked: answers.iter().map(|step| (step.ordinal, step.request)).collect(),
            queue: answers.into(),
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

    /// The answer due next, which the caller has checked is the one it wants.
    fn take(&mut self) -> ToolAnswer {
        self.queue
            .pop_front()
            .map_or_else(|| ToolAnswer::Refused(String::new()), |step| from_record(step.answer))
    }

    /// The program left the recorded path; everything from here runs live.
    fn diverged(&mut self) {
        self.queue.clear();
        self.asked.clear();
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

/// `mcp_run_script` bound to the turn that runs it.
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
    /// The turn the program runs in, which its MCP calls' idempotency keys name.
    turn: Option<TurnId>,
    /// The interrupted script call this one repeats, or itself; `None` when its id is enough.
    operation: Option<ToolCallId>,
    /// Held while the turn's approver judges one of the program's calls.
    /// Calls run side by side, but a person is asked one question at a time.
    approving: Mutex<()>,
    /// The program's calls refused for what they asked, for the turn to count.
    refusals: RefCell<Vec<ScriptRefusal>>,
}

impl<'m, 'a> ScriptRunTool<'m, 'a> {
    /// The registered script tool, for one call on `machine`.
    #[must_use]
    pub fn new(registered: &'m dyn Tool, machine: &'m ToolMachine<'a>, access: Access<'m>) -> Self {
        Self {
            registered,
            machine,
            access,
            turn: None,
            operation: None,
            approving: Mutex::new(()),
            refusals: RefCell::new(Vec::new()),
        }
    }

    /// The same tool, running a program in `turn`.
    ///
    /// The program's calls take their ids from this call's, so they repeat
    /// across turns as it does, and the turn is what keeps their MCP
    /// idempotency keys apart.
    #[must_use]
    pub const fn in_turn(mut self, turn: Option<TurnId>) -> Self {
        self.turn = turn;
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

    /// The call that first asked for what this one runs.
    fn operation<'c>(&'c self, context: &'c ToolContext) -> &'c ToolCallId {
        self.operation.as_ref().unwrap_or(&context.call_id)
    }

    /// The program's calls refused for what they asked, for the turn to count
    /// across programs.
    #[must_use]
    pub fn into_refusals(self) -> Vec<ScriptRefusal> {
        self.refusals.into_inner()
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

    /// Whether the turn has a built-in a program may call, which is enough
    /// for a program to be worth running without any MCP server.
    fn has_script_callable_builtin(&self) -> bool {
        self.machine
            .dispatcher
            .registry()
            .tools()
            .any(|tool| script_callable(tool.as_ref()))
    }

    async fn run(&self, code: &str, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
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
        let mut replay = Replay::from(recorded);
        let mut step = sandbox
            .start(code, ScriptLimits::default(), inputs, context.cancel.clone())
            .await
            .map_err(|error| ToolError::Failed(error.to_string()))?;
        let mut ledger = Ledger::default();
        let mut running: FuturesUnordered<RunningCall<'_>> = FuturesUnordered::new();
        // Deferred calls the record answers, held until their recorded turn.
        let mut held: HashMap<u32, HeldCall> = HashMap::new();
        let mut asked = CallPlace::start();
        let mut next_ordinal: u32 = 0;
        loop {
            step = match step {
                ScriptStep::Finished { result, console } => {
                    // Calls the program stopped waiting for are dropped here,
                    // which cancels whatever of them was still running.
                    ledger.abandoned = running.len() + held.len();
                    self.keep_refusals(&ledger);
                    let ceiling = self.machine.dispatcher.limit().max_bytes;
                    let outcome = ToolOutcome::text(ledger.around(&result, &console, ceiling));
                    // A program none of whose calls ran did not do what it was for, whatever
                    // it returned, and the turn counts it as the failure it is.
                    return Ok(if ledger.all_refused() {
                        outcome.as_error()
                    } else {
                        outcome
                    });
                }
                ScriptStep::Stopped { stop, console } => {
                    ledger.abandoned = running.len() + held.len();
                    self.keep_refusals(&ledger);
                    let ceiling = self.machine.dispatcher.limit().max_bytes;
                    return Ok(ToolOutcome::text(ledger.around(&stop.to_string(), &console, ceiling)).as_error());
                }
                ScriptStep::Waiting(waiting) => {
                    if context.cancel.is_cancelled() {
                        return Err(ToolError::Cancelled);
                    }
                    if let Some(ordinal) = replay.next_ordinal() {
                        if let Some(call) = held.remove(&ordinal) {
                            let answer = replay.take();
                            ledger.replayed(call.request.name(), &answer);
                            step = waiting.answer(call.deferred, answer).await;
                            continue;
                        }
                        // The program waits on something other than what the
                        // record answered next: it took another path, so
                        // nothing more of the record can be trusted.
                        replay.diverged();
                        for (ordinal, call) in held.drain() {
                            running.push(self.live(call, ordinal, context));
                        }
                    }
                    let Some(done) = running.next().await else {
                        // Dropping the run abandons the program.
                        drop(waiting);
                        return Ok(ToolOutcome::text(
                            ledger.after("the script waited on a call this turn never started"),
                        )
                        .as_error());
                    };
                    ledger.record_live(&done.call, &done.answer);
                    record(recorder, context, done.ordinal, done.request, &done.answer.answer).await;
                    waiting.answer(done.deferred, done.answer.answer).await
                }
                ScriptStep::Paused(pending) => {
                    if context.cancel.is_cancelled() {
                        return Err(ToolError::Cancelled);
                    }
                    let ordinal = next_ordinal;
                    next_ordinal = next_ordinal.saturating_add(1);
                    let digest = request_digest(pending.request());
                    let answered_by_record = replay.answers(ordinal, digest);
                    if !answered_by_record && replay.is_active() && replay.knows(ordinal) {
                        replay.diverged();
                        for (ordinal, call) in held.drain() {
                            running.push(self.live(call, ordinal, context));
                        }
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
                                // Dropping the pending call abandons the program.
                                drop(pending);
                                ledger.abandoned = running.len() + held.len();
                                return Ok(ToolOutcome::text(ledger.after(&message)).as_error());
                            }
                            asked = asked.next(digest);
                            let request = request.clone();
                            match pending.defer().await {
                                Ok((deferred, next)) => {
                                    let call = HeldCall {
                                        deferred,
                                        request,
                                        digest,
                                        place: asked,
                                    };
                                    if answered_by_record {
                                        held.insert(ordinal, call);
                                    } else {
                                        running.push(self.live(call, ordinal, context));
                                    }
                                    step = next;
                                    continue;
                                }
                                Err(pending) => {
                                    // The program is blocked on this call, so
                                    // only an answer recorded next fits here.
                                    if answered_by_record && replay.next_ordinal() == Some(ordinal) {
                                        let answer = replay.take();
                                        ledger.replayed(request.name(), &answer);
                                        step = pending.answer(answer).await;
                                        continue;
                                    }
                                    if answered_by_record {
                                        replay.diverged();
                                        for (ordinal, call) in held.drain() {
                                            running.push(self.live(call, ordinal, context));
                                        }
                                    }
                                    self.starting(context, ordinal, request.name()).await;
                                    let answer = self.inner_call(&request, context, asked).await;
                                    ledger.record_live(&request, &answer);
                                    record(recorder, context, ordinal, digest, &answer.answer).await;
                                    step = pending.answer(answer.answer).await;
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
                                    replay.diverged();
                                    for (ordinal, call) in held.drain() {
                                        running.push(self.live(call, ordinal, context));
                                    }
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
                                record(recorder, context, ordinal, digest, &answer).await;
                                pending.answer(answer).await
                            }
                        }
                    }
                }
            };
        }
    }

    /// Records that the `ordinal`th request, a call to `tool`, is about to run.
    async fn starting(&self, context: &ToolContext, ordinal: u32, tool: &str) {
        if let Some(recorder) = self.machine.script_replay {
            recorder.call_starting(&context.call_id, ordinal, tool).await;
        }
    }

    /// Starts `call` against the live tools, as the call the program asked for
    /// `ordinal`th.
    fn live<'r>(&'r self, call: HeldCall, ordinal: u32, context: &'r ToolContext) -> RunningCall<'r> {
        Box::pin(async move {
            self.starting(context, ordinal, call.request.name()).await;
            let answer = self.inner_call(&call.request, context, call.place).await;
            Finished {
                deferred: call.deferred,
                ordinal,
                request: call.digest,
                call: call.request,
                answer,
            }
        })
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
    async fn inner_call(&self, request: &ToolRequest, context: &ToolContext, place: CallPlace) -> InnerAnswer {
        let name = request.name();
        let Ok(tool_name) = ToolName::new(name.to_owned()) else {
            return InnerAnswer::invalid(self.unknown_tool(name).await);
        };
        if let Some(tool) = self.machine.dispatcher.registry().get(&tool_name) {
            if !script_callable(tool.as_ref()) {
                return InnerAnswer::invalid(format!(
                    "{name} is a built-in tool a script cannot call; a script can call MCP tools and lsp."
                ));
            }
            return self.builtin_call(tool_name, request, context, place.ordinal).await;
        }
        if name == LSP {
            return ToolAnswer::Refused(
                "this session has no language servers configured, so lsp cannot be called.".to_owned(),
            )
            .into();
        }
        let Some(caller) = self.machine.dynamic_tools else {
            return ToolAnswer::Refused(NO_MCP_RUNTIME.to_owned()).into();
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
                match approve(approver, &call, self.machine.admission, self.access).await {
                    Err(refusal) => return refusal.into(),
                    Ok(answered) => answered,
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
            .scope_mcp_call(DynamicMcpTool::new(call.name.clone(), Arc::clone(caller)), self.turn)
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
    /// Admits and runs a program's call to a built-in that allows it, exactly
    /// as the model's own call to it would be: its arguments checked, the
    /// turn's approver asked, and the turn's dispatcher, with its permission
    /// gate, output ceiling and read tracker, running it.
    async fn builtin_call(
        &self,
        tool_name: ToolName,
        request: &ToolRequest,
        context: &ToolContext,
        ordinal: usize,
    ) -> InnerAnswer {
        let name = request.name();
        let Ok(call_id) = ToolCallId::new(format!("{}:script:{ordinal}", context.call_id)) else {
            return ToolAnswer::Refused("the call could not be given an id.".to_owned()).into();
        };
        let call = ToolCall::local(call_id.clone(), tool_name, request.arguments_json().to_owned());
        match validate_tool_call_with_access(self.machine, &[], &call, self.access).await {
            Ok(ToolCallValidation::Valid) => {}
            Ok(ToolCallValidation::Failure(reason)) => return InnerAnswer::invalid(reason),
            Ok(ToolCallValidation::NotRegistered) => {
                return InnerAnswer::invalid(format!("{name} is not available in this session."));
            }
            Err(error) => return ToolAnswer::Refused(error.reason).into(),
        }
        let inner_context = context.for_call(call_id);
        let answered = match self.machine.approver {
            None => false,
            Some(approver) => {
                let _one_question_at_a_time = self.approving.lock().await;
                match approve(approver, &call, self.machine.admission, self.access).await {
                    Err(refusal) => return refusal.into(),
                    Ok(answered) => answered,
                }
            }
        };
        let approved = answered.then(|| self.machine.dispatcher.admitting(&context.session_id, &call));
        let dispatcher = approved.as_ref().unwrap_or(self.machine.dispatcher);
        let outcome = dispatcher.dispatch(&call, &inner_context).await;
        if outcome.is_success() {
            ToolAnswer::Value(as_json(&outcome.content)).into()
        } else {
            ToolAnswer::Refused(outcome.content).into()
        }
    }
}

/// Whether a program may call `tool`: it says so, and it changes nothing.
fn script_callable(tool: &dyn Tool) -> bool {
    tool.script_callable() && tool.spec().risk == ToolRisk::ReadOnly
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
        self.registered.is_available(host) && (self.has_mcp_runtime() || self.has_script_callable_builtin())
    }

    fn unavailable_reason(&self, host: &Host) -> String {
        if self.registered.is_available(host) {
            NO_MCP_RUNTIME.to_owned()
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

/// Asks the turn's approver about one of a program's calls, judging the tool
/// it names by what the live catalogue holds.
///
/// `Ok(true)` when a person or the automatic review said yes to this call.
/// `Ok(false)` when it was admitted without anyone answering, which is no
/// approval: the gate alone then decides.
async fn approve(
    approver: crate::tool_contracts::NestedCallApprover<'_>,
    call: &ToolCall,
    admission: Option<&dyn DynamicToolAdmission>,
    access: Access<'_>,
) -> Result<bool, ToolAnswer> {
    let name = call.name.as_str();
    let change = CallChange::none();
    let existence = LiveCatalogue { admission, access };
    match approver
        .permission
        .decide_nested(call, &change, &existence, approver.authority)
        .await
    {
        Ok(PermissionOutcome::Admitted {
            authority: ToolExecutionAuthority::Ordinary,
            human_approval,
            auto_review,
            ..
        }) => Ok(human_approval != HumanApprovalProvenance::None || auto_review.is_some()),
        Ok(PermissionOutcome::Admitted { .. }) => Err(ToolAnswer::Refused(format!(
            "{name} was admitted with an authority a program's call cannot carry."
        ))),
        Ok(PermissionOutcome::Refused {
            denial,
            tool_failure,
            feedback,
            rule,
            ..
        }) => {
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
            Err(ToolAnswer::Refused(message))
        }
        Err(error) => Err(ToolAnswer::Refused(error.to_string())),
    }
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
    fn replayed(&mut self, name: &str, answer: &ToolAnswer) {
        self.record(name, answer);
        self.replayed_calls += 1;
    }

    fn record(&mut self, name: &str, answer: &ToolAnswer) {
        self.calls
            .push((name.to_owned(), matches!(answer, ToolAnswer::Value(_))));
    }

    /// Whether the program made calls and every one of them was refused.
    fn all_refused(&self) -> bool {
        !self.calls.is_empty() && self.calls.iter().all(|(_, ran)| !ran)
    }

    /// A call answered live, remembered by its arguments when they were what it was refused for.
    fn record_live(&mut self, call: &ToolRequest, answer: &InnerAnswer) {
        self.record(call.name(), &answer.answer);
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

    /// `body`, then a line naming every call and whether it ran, and how many
    /// catalogue lookups the program made.
    fn after(&self, body: &str) -> String {
        let mut text = body.to_owned();
        text.push_str(&self.line());
        text
    }

    /// `body`, what the program printed, and the line of calls, with `body`
    /// cut so that all of it fits in `ceiling` bytes.
    ///
    /// The turn's output ceiling would otherwise cut the whole text from the
    /// end, which loses the console and the line of calls: the two parts that
    /// say why a result is what it is. So `body` gives way instead, with a
    /// line saying how much of it was shown. It is cut rather than refused
    /// because the calls that produced it already ran, and some may have
    /// changed something; a model that needs the rest can run a narrower
    /// program without repeating those.
    fn around(&self, body: &str, console: &ScriptConsole, ceiling: usize) -> String {
        let mut tail = String::new();
        if console.is_empty() && body == "null" {
            tail.push_str(RETURNED_NOTHING);
            if !self.calls.is_empty() {
                tail.push_str(CALLS_ALREADY_RAN);
            }
        }
        if !console.is_empty() {
            tail.push_str("\n\n[console]\n");
            tail.push_str(console.as_str().trim_end_matches('\n'));
        }
        tail.push_str(&self.line());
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
            let kept = prefix_by_bytes(body, room.saturating_sub(notice(body.len()).len()));
            format!("{kept}{}", notice(kept.len()))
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
        text.push_str("\n\n[mcp_run_script made ");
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
