//! The code-mode [`ScriptSandbox`] on djs, a `no_std` Rust JavaScript engine.
//!
//! djs keeps a whole VM in one byte arena. [`DjsScriptSandbox::new`] compiles
//! the setup below into a snapshot once; every run copies that image into a
//! fresh instance (a few microseconds), so a run needs no component, no
//! wasmtime store and no thread. Nothing a program defines survives into the
//! next run.
//!
//! A program sees what the QuickJS component gives it, spelled the same way:
//! `mcp`, `lsp` and `console`, `Math.random` drawn from the run's seed with the
//! same generator, the run's start time as the clock, the same console bound
//! and errors that name the lines the model wrote. The two engines run one
//! suite of claims (`tests/script_sandbox_contract.rs` in
//! `trogonai-harness-host-native`).
//!
//! Tool calls are async host functions, so `Promise.all` over calls holds them
//! all open at once and the core may defer each. Catalogue lookups are sync
//! host functions: the run is blocked until the core answers them.

use std::collections::{HashMap, VecDeque};

use async_trait::async_trait;
use djs_embed::{CallId, Error, HostFn, Instance, Limits, Snapshot, Source, Step, Throw, Value};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::{
    DeferrableRun, Deferred, PausedRun, PendingRequest, ScriptConsole, ScriptInputs, ScriptLimits, ScriptRequest,
    ScriptSandbox, ScriptStartError, ScriptStep, ScriptStopError, SearchDetail, ToolAnswer, ToolRequest, ToolSearch,
    WaitingOn, WaitingRun,
};

mod constants;
use constants::{
    DESCRIBE_TOOL, HOST_FUNCTIONS, LIST_SERVERS, MAX_MESSAGE_BYTES, SEARCH_TOOLS, SETUP, SLICE_FUEL, WRITE_CONSOLE,
};

/// Runs model-written programs in djs instances made from one snapshot.
#[derive(Clone)]
pub struct DjsScriptSandbox {
    snapshot: Snapshot,
}

impl std::fmt::Debug for DjsScriptSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DjsScriptSandbox")
            .field("image_bytes", &self.snapshot.image_len())
            .finish()
    }
}

impl DjsScriptSandbox {
    /// Compiles the setup into a snapshot (well under a millisecond).
    ///
    /// # Errors
    ///
    /// The engine's message when the setup does not build, which is a bug here.
    pub fn new() -> Result<Self, String> {
        let builder = HOST_FUNCTIONS.iter().fold(
            // Builtins stay writable, as in QuickJS: each run has its own
            // instance, and the seed is installed by replacing `Math.random`.
            Snapshot::builder().frozen_builtins(false),
            |builder, &(id, name, is_async)| {
                builder.host_fn(if is_async {
                    HostFn::asynchronous(id, name)
                } else {
                    HostFn::sync(id, name)
                })
            },
        );
        let snapshot = builder
            .source(Source::script("setup.js", SETUP))
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self { snapshot })
    }
}

#[async_trait]
impl ScriptSandbox for DjsScriptSandbox {
    async fn start(
        &self,
        program: &str,
        limits: ScriptLimits,
        inputs: ScriptInputs,
        cancel: CancelToken,
    ) -> Result<ScriptStep, ScriptStartError> {
        let unavailable = |error: Error| ScriptStartError::Unavailable(error.to_string());
        let mut vm = self
            .snapshot
            .instantiate(Limits {
                memory: limits.memory_bytes(),
                fuel: limits.fuel(),
                slice: SLICE_FUEL,
                deadline: Some(limits.deadline()),
            })
            .map_err(unavailable)?;
        let started_ms = inputs
            .started_at()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |since| since.as_secs_f64() * 1000.0);
        vm.set_now(started_ms).map_err(unavailable)?;
        let seed = inputs.seed();
        let mut run = Run {
            vm,
            cancel,
            console: String::new(),
            unreported: VecDeque::new(),
            deferred: HashMap::new(),
            next_deferred: 0,
        };
        let started = run.vm.start(
            "__run",
            &[
                Value::Str(program),
                // A JavaScript number holds 53 bits, so the seed crosses as halves.
                Value::Number(seed_half(seed >> 32)),
                Value::Number(seed_half(seed)),
                Value::Number(started_ms),
            ],
        );
        if let Err(error) = started {
            return Ok(run.stopped(&error));
        }
        Ok(run.advance())
    }
}

/// One run: the instance and what the core owes it.
struct Run {
    vm: Instance,
    cancel: CancelToken,
    console: String,
    /// Async calls the program made that the core has not been shown yet.
    unreported: VecDeque<CallId>,
    /// Calls the core deferred, by the id it holds.
    deferred: HashMap<u64, CallId>,
    next_deferred: u64,
}

/// A pause on one call, sync (blocked) or async (deferrable).
struct Pause {
    run: Run,
    call: CallId,
}

impl Run {
    fn end(self, stop: ScriptStopError) -> ScriptStep {
        ScriptStep::Stopped {
            stop,
            console: ScriptConsole::new(self.console),
        }
    }

    fn stopped(self, error: &Error) -> ScriptStep {
        let stop = match error {
            Error::Exception(exception) => ScriptStopError::Threw(truncate(exception.message.clone())),
            Error::Syntax { message, .. } => ScriptStopError::Threw(truncate(message.clone())),
            Error::OutOfFuel { .. } => ScriptStopError::OutOfFuel,
            Error::OutOfMemory => ScriptStopError::OutOfMemory,
            Error::Deadline => ScriptStopError::DeadlineExceeded,
            Error::NeverSettles => {
                ScriptStopError::Threw("the program is waiting on something that will never finish".to_owned())
            }
            other => ScriptStopError::Engine(other.to_string()),
        };
        self.end(stop)
    }

    /// Runs until the program needs the core: a request, a wait, or its end.
    fn advance(mut self) -> ScriptStep {
        loop {
            if let Some(call) = self.unreported.pop_front() {
                return self.pause_async(call);
            }
            if self.cancel.is_cancelled() {
                return self.end(ScriptStopError::Cancelled);
            }
            let step = match self.vm.step() {
                Ok(step) => step,
                Err(error) => return self.stopped(&error),
            };
            match step {
                Step::Done => return self.finish(),
                Step::Yield => {}
                Step::Wait(started) => {
                    if started.is_empty() {
                        return ScriptStep::Waiting(WaitingRun::new(Box::new(self)));
                    }
                    self.unreported.extend(started);
                }
                Step::HostCall(id) => match self.sync_call(id) {
                    Ok(step) => return step,
                    Err(run) => self = *run,
                },
            }
        }
    }

    /// Reads the tagged result `__run` settled with.
    fn finish(self) -> ScriptStep {
        let tagged = match self.vm.result() {
            Ok(value) => value.as_str().map(std::borrow::Cow::into_owned),
            Err(error) => return self.stopped(&error),
        };
        let Some(tagged) = tagged else {
            return self.end(ScriptStopError::Engine("the run settled with no result".to_owned()));
        };
        match tagged.split_at_checked(1) {
            Some(("R", json)) => ScriptStep::Finished {
                result: json.to_owned(),
                console: ScriptConsole::new(self.console),
            },
            Some(("I", _)) => self.end(ScriptStopError::InvalidResult),
            Some(("T", message)) => self.end(ScriptStopError::Threw(truncate(message.to_owned()))),
            _ => self.end(ScriptStopError::Engine(format!("an unknown result: {tagged}"))),
        }
    }

    fn pause_async(mut self, call: CallId) -> ScriptStep {
        let request = match self.vm_host_call_args(call) {
            Ok(args) => ScriptRequest::CallTool(ToolRequest::new(
                args.text(0).unwrap_or_default(),
                args.text(1).unwrap_or_default(),
            )),
            Err(error) => return self.stopped(&error),
        };
        ScriptStep::Paused(PendingRequest::deferrable(request, Box::new(Pause { run: self, call })))
    }

    /// Serves `console` and goes on (`Err(self)`), or pauses on a catalogue
    /// lookup, which only an answer moves past.
    fn sync_call(mut self, id: CallId) -> Result<ScriptStep, Box<Run>> {
        let (fn_id, args) = match self.vm_host_call(id) {
            Ok(call) => call,
            Err(error) => return Ok(self.stopped(&error)),
        };
        let request = match fn_id {
            WRITE_CONSOLE => {
                let keep_printing = self.print(&args.text(0).unwrap_or_default());
                // Answering a call the instance just made cannot fail.
                let _ = self.vm.resolve(id, Ok(Value::Bool(keep_printing)));
                return Err(Box::new(self));
            }
            LIST_SERVERS => ScriptRequest::ListServers,
            DESCRIBE_TOOL => ScriptRequest::DescribeTool(args.text(0).unwrap_or_default()),
            SEARCH_TOOLS => ScriptRequest::SearchTools(ToolSearch {
                query: args.text(0).unwrap_or_default(),
                server: args.text(1),
                // `mcp.search` checked it is a whole number within u32.
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "checked by the setup to be a whole number within u32"
                )]
                limit: args.number(2) as u32,
                detail: match args.text(3).as_deref() {
                    Some("name") => SearchDetail::Name,
                    Some("schema") => SearchDetail::Schema,
                    _ => SearchDetail::Description,
                },
            }),
            _ => {
                let _ = self.vm.resolve(id, Err(Throw::error("unknown host function")));
                return Err(Box::new(self));
            }
        };
        Ok(ScriptStep::Paused(PendingRequest::new(
            request,
            Box::new(Pause { run: self, call: id }),
        )))
    }

    fn vm_host_call(&mut self, id: CallId) -> Result<(u32, Args), Error> {
        let call = self.vm.host_call(id)?;
        let fn_id = call.fn_id();
        Ok((fn_id, Args::read(&call)))
    }

    fn vm_host_call_args(&mut self, id: CallId) -> Result<Args, Error> {
        self.vm_host_call(id).map(|(_, args)| args)
    }

    /// Keeps one printed line within [`ScriptConsole::MAX_BYTES`], and then,
    /// once, the line saying the rest was not kept. Answers whether the
    /// program may go on printing.
    ///
    /// A line that does not fit is not kept at all, since a line cut short
    /// reads as one the program printed; only a first line is cut, so that a
    /// program whose one line is too long still shows something. This is the
    /// QuickJS component's bound, so the two read the same.
    fn print(&mut self, line: &str) -> bool {
        let room = ScriptConsole::MAX_BYTES - ScriptConsole::TRUNCATED.len() - 1;
        // Each line costs its bytes and the newline that ends it.
        if self.console.len() + line.len() < room {
            self.console.push_str(line);
            self.console.push('\n');
            return true;
        }
        if self.console.is_empty() {
            let mut end = room.saturating_sub(1).min(line.len());
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            if end > 0 {
                self.console.push_str(&line[..end]);
                self.console.push('\n');
            }
        }
        self.console.push_str(ScriptConsole::TRUNCATED);
        self.console.push('\n');
        false
    }

    fn deliver(&mut self, call: CallId, answer: ToolAnswer) {
        let reply = match &answer {
            ToolAnswer::Value(json) => Ok(Value::Str(json)),
            ToolAnswer::Refused(why) => Err(Throw::error(why.clone())),
        };
        // A call the program stopped waiting for may already be dropped; its
        // answer is unwanted, which is not an error.
        let _ = self.vm.resolve(call, reply);
    }
}

/// A host call's arguments, copied out of the instance.
struct Args(Vec<(Option<String>, Option<f64>)>);

impl Args {
    fn read(call: &djs_embed::HostCall<'_>) -> Self {
        Self(
            (0..call.len())
                .map(|index| {
                    let arg = call.arg(index);
                    (arg.as_str().map(std::borrow::Cow::into_owned), arg.as_number())
                })
                .collect(),
        )
    }

    fn text(&self, index: usize) -> Option<String> {
        self.0.get(index).and_then(|(text, _)| text.clone())
    }

    fn number(&self, index: usize) -> f64 {
        self.0.get(index).and_then(|(_, number)| *number).unwrap_or(0.0)
    }
}

#[async_trait]
impl PausedRun for Pause {
    async fn resume(self: Box<Self>, answer: ToolAnswer) -> ScriptStep {
        let Pause { mut run, call } = *self;
        run.deliver(call, answer);
        run.advance()
    }
}

#[async_trait]
impl DeferrableRun for Pause {
    async fn defer(self: Box<Self>) -> (Deferred, ScriptStep) {
        let Pause { mut run, call } = *self;
        let id = run.next_deferred;
        run.next_deferred += 1;
        run.deferred.insert(id, call);
        (Deferred::new(id), run.advance())
    }
}

#[async_trait]
impl WaitingOn for Run {
    async fn answer(mut self: Box<Self>, deferred: Deferred, answer: ToolAnswer) -> ScriptStep {
        let Some(call) = self.deferred.remove(&deferred.id()) else {
            return self.end(ScriptStopError::Engine(
                "answered a call that was never deferred".to_owned(),
            ));
        };
        self.deliver(call, answer);
        (*self).advance()
    }
}

/// The low 32 bits of `bits`, exactly representable as a JavaScript number.
fn seed_half(bits: u64) -> f64 {
    f64::from(u32::try_from(bits & 0xffff_ffff).unwrap_or(u32::MAX))
}

fn truncate(mut text: String) -> String {
    if text.len() > MAX_MESSAGE_BYTES {
        let mut end = MAX_MESSAGE_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("...");
    }
    text
}
