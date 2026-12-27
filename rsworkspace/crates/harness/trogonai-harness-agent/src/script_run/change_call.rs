//! A program's call to a built-in: a read, a change to a file, or a command.
//!
//! A change goes through what the model's own would, in the same order and
//! through the same functions: the hooks, preparing and staging, the approver
//! with the difference in front of it, and the commit held to exactly what was
//! approved. What is added is the account a program's calls need because the
//! model never sees them: a change is written down before it can take effect,
//! and its ending after.
//!
//! A command is a change here whatever it does. It is judged by the function
//! that judges a file change, so the rules, the hooks, the authority in force
//! and the person all see it, and it runs on the authority that produced, to
//! its end. What it answers is made of how it ended, not of the text a model
//! would be shown.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::future::{Future, poll_fn};
use std::path::PathBuf;
use std::pin::pin;
use std::sync::Arc;

use serde::Serialize;
use trogonai_harness_contracts::{
    CommandEnding, MutationApprover, ScriptCommand, ScriptCommands, Tool, ToolContext, is_permission_denied,
};
use trogonai_harness_host::{CancelToken, ToolAnswer};
use trogonai_harness_permissions::SessionGrants;
use trogonai_harness_text::{clip_head_tail, mask_secrets};
use trogonai_harness_tooling::Registry;
use trogonai_harness_tooling::command_admission::{PermissionOutcome, ToolExecutionAuthority};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolLifecycleId};

use super::changes::Starting;
use super::{AskedCall, InnerAnswer, LiveCatalogue, ScriptRunTool, approve, cannot_carry, refusal, to_record};
use crate::change_admission::{
    CallSubject, Judged, Judging, JudgingFailedError, NestedChanges, ReaskThroughPermission, StagedCall,
    change_approver, stage_call,
};
use crate::constants::{
    NO_CHANGE_APPROVER, NO_COMMAND_APPROVER, STOPPED_BEFORE_RUNNING, STOPPED_WHILE_RUNNING, TIMED_OUT_OUTPUT_BYTES,
};
use crate::file_change::FileChange;
use crate::lifecycle::{PreToolUseCheckpoint, PreparedToolCall, TurnCancelledError, prepare_tool_call};
use crate::live_authority::{LiveAuthorityRefusal, resolve_live_authority};
use crate::parallel_execution::ToolRunError;
use crate::portable_journal::{ChangeEnding, ScriptChangeEnd, ScriptChangeStart};
use crate::runtime_deps::{ResolvedLiveToolAuthority, ToolCallValidation};
use crate::script_change::{CommandLine, ScriptChange};
use crate::step_run::CallChange;
use crate::tool_contracts::{NestedCallApprover, ToolExecutionRequest, ToolExecutionResult, ToolExecutionStatus};
use crate::tool_runtime::{ToolMachine, execute_authorized_with_access, validate_tool_call_with_access};

/// What a call was admitted with.
struct Admitted<'a> {
    authority: ToolExecutionAuthority<'a>,
    /// Who a host that commits a staged change is told approved it.
    approver: Option<MutationApprover>,
    /// The authority in force when the answer came back, when it was read again.
    live: Option<Box<ResolvedLiveToolAuthority>>,
    /// What the person said while approving it.
    said: Option<String>,
}

impl<'a> Admitted<'a> {
    const fn with(authority: ToolExecutionAuthority<'a>) -> Self {
        Self {
            authority,
            approver: None,
            live: None,
            said: None,
        }
    }
}

/// Which kind of change a call to a built-in makes, when it makes one.
#[derive(Clone, Copy)]
enum Kind<'t> {
    File,
    Command(&'t dyn ScriptCommands),
}

impl<'t> Kind<'t> {
    fn of(tool: &'t dyn Tool) -> Option<Self> {
        match tool.script_commands() {
            Some(commands) => Some(Self::Command(commands)),
            None => tool.declared_file_change().map(|_| Self::File),
        }
    }

    const fn commands(self) -> Option<&'t dyn ScriptCommands> {
        match self {
            Self::File => None,
            Self::Command(commands) => Some(commands),
        }
    }
}

/// What a command answers a program with.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CommandAnswer<'a> {
    exit_code: i64,
    output: &'a str,
    truncated: bool,
}

/// How a change that was started came out.
struct Outcome {
    /// `None` when nobody can say whether it took effect.
    ending: Option<ChangeEnding>,
    answer: ToolAnswer,
}

impl ScriptRunTool<'_, '_> {
    /// Admits and runs a program's call to a built-in that allows it, exactly
    /// as the model's own call to it would be: its arguments made explicit and
    /// checked, the turn's approver asked, and the call run through the path a
    /// direct call takes, on the authority that approval produced.
    ///
    /// Answers with the text a direct call would show the model, as `spelled`
    /// makes JSON of it. Only that reaches the program: the call is no call of
    /// the model's, so it is not written into the turn's journal of those, and
    /// what it read is not taken as something the model saw.
    pub(super) async fn builtin_call(
        &self,
        tool: &Arc<dyn Tool>,
        asked: &AskedCall,
        context: &ToolContext,
        spelled: fn(&str) -> String,
    ) -> InnerAnswer {
        // Named as asked until the handlers have had their say, and then as
        // it would run.
        let command = RefCell::new(self.asked_command(&asked.request).map(|(_, command)| command));
        let answer = match self.admit_and_run(tool, asked, context, spelled, &command).await {
            Ok(answer) | Err(answer) => answer,
        };
        // A command that started, or that the turn was stopped before, is
        // settled; every other one was turned away.
        if let Some(command) = command.into_inner().filter(|_| !answer.settled) {
            let name = tool.spec().name.clone();
            self.changes.borrow_mut().refuse(asked.ordinal, name, command, false);
        }
        answer
    }

    async fn admit_and_run(
        &self,
        tool: &Arc<dyn Tool>,
        asked: &AskedCall,
        context: &ToolContext,
        spelled: fn(&str) -> String,
        named: &RefCell<Option<CommandLine>>,
    ) -> Result<InnerAnswer, InnerAnswer> {
        let name = asked.request.target().name();
        let refused = InnerAnswer::refused;
        let kind = Kind::of(tool.as_ref());
        let commands = kind.and_then(Kind::commands);
        let call_id = ToolCallId::new(format!("{}:script:{}", context.call_id, asked.place.ordinal))
            .map_err(|_| refused("the call could not be given an id.".to_owned()))?;
        let outer = self.machine.dispatcher;
        let call = ToolCall::local(
            call_id.clone(),
            tool.spec().name.clone(),
            asked.request.arguments_json().to_owned(),
        );
        let nested = self.machine.approver.and_then(|approver| approver.changes);
        let call = match nested.filter(|_| kind.is_some()) {
            Some(nested) => offer_to_hooks(nested, call, context).await?,
            None => call,
        };
        // The rules and the person judge the arguments the tool will run with.
        let call = outer.registry().canonical_call(&call).unwrap_or(call);
        let command = match commands {
            None => None,
            Some(commands) => {
                let command = serde_json::from_str(&call.arguments_json)
                    .map_err(|error| format!("arguments were not valid JSON: {error}"))
                    .and_then(|arguments| commands.script_command(&arguments));
                // What it cannot run is no command of the program's to list.
                named.replace(command.as_ref().ok().map(|command| CommandLine::of(command.command())));
                Some(command.map_err(InnerAnswer::invalid)?)
            }
        };
        match validate_tool_call_with_access(self.machine, &[], &call, self.access).await {
            Ok(ToolCallValidation::Valid) => {}
            Ok(ToolCallValidation::Failure(reason)) => return Err(InnerAnswer::invalid(reason)),
            Ok(ToolCallValidation::NotRegistered) => {
                return Err(InnerAnswer::invalid(format!(
                    "{name} is not available in this session."
                )));
            }
            Err(error) => return Err(refused(error.reason)),
        }
        let inner_context = context.for_call(call_id.clone());
        let change = match nested {
            // Only what is staged needs what a nested change is prepared with.
            _ if tool.file_mutation().is_none() => CallChange::none(),
            None => return Err(refused(NO_CHANGE_APPROVER.to_owned())),
            Some(nested) => {
                match stage_call(&call, None, nested.preparation, nested.turn, self.max_result_bytes()).await {
                    StagedCall::Ready(prepared) => CallChange::of(prepared),
                    StagedCall::Refused(reason) => return Err(refused(reason)),
                    StagedCall::Stale => return Err(refused(format!("{name} no longer names the file it did."))),
                }
            }
        };
        let (admitted, dispatcher) = match self.machine.approver {
            None if commands.is_some() => return Err(refused(NO_COMMAND_APPROVER.to_owned())),
            // Nobody decides for this turn, so the dispatcher's gate decides alone.
            None => (
                Admitted::with(ToolExecutionAuthority::Ordinary),
                outer.without_read_tracker(),
            ),
            Some(approver) => {
                let _one_question_at_a_time = self.approving.lock().await;
                let admitted = match approver.changes.filter(|_| kind.is_some()) {
                    Some(nested) => self.judge_change(approver, nested, &call, &change, context).await?,
                    None => Admitted::with(
                        approve(approver, &call, &change, self.machine.admission, self.access)
                            .await?
                            .authority,
                    ),
                };
                (
                    carried(admitted, name, commands.is_some())?,
                    outer.admitting(&context.session_id, &call).without_read_tracker(),
                )
            }
        };
        let dispatcher = match commands {
            None => dispatcher,
            Some(commands) => {
                let Ok(registry) = Registry::new().with(commands.running_to_the_end()) else {
                    return Err(refused(format!("{name} could not be prepared.")));
                };
                dispatcher.for_registry(registry)
            }
        };
        // A command can be stopped on its own, for a program that ends while it
        // runs, and stops with the turn.
        let stop = CancelToken::new();
        let inner_context = if commands.is_some() {
            ToolContext {
                cancel: stop.clone(),
                ..inner_context
            }
        } else {
            inner_context
        };
        let machine = ToolMachine {
            dispatcher: &dispatcher,
            context: &inner_context,
            approver: None,
            journal: None,
            script_replay: None,
            ..*self.machine
        };
        let what = match (&command, kind) {
            (Some(command), _) => Some(ScriptChange::ran(CommandLine::of(command.command()))),
            (None, Some(_)) => Some(described(tool.as_ref(), &call, &change, context).await?.into()),
            (None, None) => None,
        };
        let grants = SessionGrants::new();
        let mut execution = ToolExecutionRequest::new(call, admitted.authority, &grants, &[], self.max_result_bytes());
        execution.mutation_approver = admitted.approver;
        execution.lifecycle_id = self
            .invocation
            .map(|invocation| ToolLifecycleId::new(invocation.turn_id, call_id));
        execution.live_authority = admitted
            .live
            .as_deref()
            .or_else(|| self.machine.approver.and_then(|approver| approver.authority))
            .map(|live| live.authority.clone());
        let Some(what) = what else {
            return Ok(
                match execute_authorized_with_access(&machine, execution, self.access).await {
                    Ok(result) if result.status == ToolExecutionStatus::Success => {
                        ToolAnswer::Value(spelled(&result.model_output)).into()
                    }
                    Ok(result) => refused(result.model_output),
                    Err(error) => refused(error.to_string()),
                },
            );
        };
        if context.cancel.is_cancelled() {
            return Err(InnerAnswer::stopped());
        }
        // Before the start is written down: from then on a program that ends
        // waits for the command, so it has to be able to stop it.
        if command.is_some() {
            self.running_command.replace(Some(stop.clone()));
        }
        let begun = self.begin(tool.as_ref(), asked, context, what, admitted.said).await;
        if begun.is_err() {
            self.running_command.replace(None);
        }
        begun?;
        let running = execute_authorized_with_access(&machine, execution, self.access);
        let outcome = match command {
            None => self.came_out(tool.as_ref(), &change, running.await, spelled),
            // Stopped while its start was being written down.
            Some(_) if stop.is_cancelled() || context.cancel.is_cancelled() => Outcome {
                ending: Some(ChangeEnding::NothingChanged),
                answer: ToolAnswer::Refused(STOPPED_BEFORE_RUNNING.to_owned()),
            },
            Some(command) => command_came_out(&command, stopping_with(&context.cancel, &stop, running).await),
        };
        self.running_command.replace(None);
        Ok(self.finish(asked, context, outcome).await)
    }

    /// Asks the turn's approver about a change the way it is asked about a
    /// direct one: under the authority in force, answered from what a person
    /// already refused, and checked again when that authority moved meanwhile.
    async fn judge_change<'c>(
        &'c self,
        approver: NestedCallApprover<'c>,
        nested: NestedChanges<'c>,
        call: &ToolCall,
        change: &'c CallChange,
        context: &ToolContext,
    ) -> Result<Admitted<'c>, InnerAnswer> {
        let refused = InnerAnswer::refused;
        let arguments = serde_json::from_str(&call.arguments_json).unwrap_or(serde_json::Value::Null);
        let subject = CallSubject::of(nested.provider, nested.preparation, call, &arguments, change)
            .await
            .map_err(|error| refused(error.to_string()))?;
        let read = match &subject {
            None => None,
            Some(subject) => {
                let live = resolve_live_authority(subject.provider, subject.request(call))
                    .await
                    .map_err(|error| refused(error.to_string()))?;
                if let Some(refusal) = LiveAuthorityRefusal::of(&live) {
                    return Err(refused(refusal.not_executed().deferral().output().to_owned()));
                }
                Some(Box::new(live))
            }
        };
        let live = read.as_deref().or(approver.authority);
        let existence = LiveCatalogue {
            admission: self.machine.admission,
            access: self.access,
        };
        let judged = Judging {
            call,
            change,
            subject: subject.as_ref(),
            generation: live.map_or(0, |live| live.authority.generation),
            reask: &ReaskThroughPermission {
                permission: approver.permission,
                call,
                change,
                review: None,
            },
            denials: nested.denials,
            recording: nested.recording,
            cancel: &context.cancel,
        }
        .settle(approver.permission.decide_nested(call, change, &existence, live))
        .await;
        let (outcome, refreshed) = match judged {
            Ok(Judged::Answered { outcome, refreshed, .. }) => (*outcome, refreshed),
            Ok(Judged::Stopped) => return Err(InnerAnswer::stopped()),
            Err(JudgingFailedError::Asking(error)) => return Err(refused(error.to_string())),
            Err(JudgingFailedError::Revalidating(error)) => return Err(refused(error.to_string())),
        };
        match outcome {
            PermissionOutcome::Admitted {
                authority,
                human_approval,
                auto_review,
                feedback,
            } => Ok(Admitted {
                approver: change_approver(&authority, human_approval, auto_review),
                authority,
                live: refreshed.or(read),
                said: feedback,
            }),
            PermissionOutcome::Refused {
                denial,
                tool_failure,
                feedback,
                rule,
                ..
            } => Err(refusal(call, denial, tool_failure, feedback, rule).into()),
        }
    }

    /// Writes down that a change is about to be made, in the account and in
    /// the journal, or refuses it because the journal could not take it.
    async fn begin(
        &self,
        tool: &dyn Tool,
        asked: &AskedCall,
        context: &ToolContext,
        change: ScriptChange,
        said: Option<String>,
    ) -> Result<(), InnerAnswer> {
        let name = &tool.spec().name;
        let nothing_happened = if change.is_command() {
            "did not run"
        } else {
            "changed nothing"
        };
        // First in the account: from here on the run may be dropped at any
        // point, and a change that never happened is the lesser untruth.
        self.changes.borrow_mut().start(Starting {
            ordinal: asked.ordinal,
            tool: name.clone(),
            change: change.clone(),
            said,
        });
        let Some(recorder) = self.machine.script_replay else {
            return Ok(());
        };
        recorder
            .change_starting(ScriptChangeStart {
                call: context.call_id.clone(),
                ordinal: asked.ordinal,
                request: asked.digest,
                tool: name.clone(),
                change,
            })
            .await
            .map_err(|error| {
                self.changes.borrow_mut().withdraw(asked.ordinal);
                InnerAnswer::refused(format!(
                    "{name} {nothing_happened}: the session could not record that it was starting ({error}), \
                     so running this script again could not have told whether it had."
                ))
            })
    }

    /// Reads what became of a started change off its result, and keeps what
    /// the turn has to act on.
    fn came_out(
        &self,
        tool: &dyn Tool,
        change: &CallChange,
        ran: Result<ToolExecutionResult, ToolRunError>,
        spelled: fn(&str) -> String,
    ) -> Outcome {
        let failed = |ending, reason: String| Outcome {
            ending,
            answer: ToolAnswer::Refused(reason),
        };
        let result = match ran {
            Ok(result) => result,
            Err(ToolRunError::Cancelled) => return failed(None, "cancelled".to_owned()),
            Err(error) => return failed(Some(ChangeEnding::Failed), error.to_string()),
        };
        if result.cancelled {
            return failed(None, result.model_output);
        }
        if result.status != ToolExecutionStatus::Success {
            // Only the gate answers with this body, and it answers before
            // anything runs.
            let ending = if is_permission_denied(&result.model_output) {
                ChangeEnding::NothingChanged
            } else {
                ChangeEnding::Failed
            };
            return failed(Some(ending), result.model_output);
        }
        let touched = result
            .tool_result_memory
            .as_ref()
            .and_then(|memory| memory.observations())
            .map(|observed| observed.touched_paths.clone())
            .unwrap_or_default();
        let made = made_something(tool, change, &result, &touched);
        let handoff = result.committed_file_handoff.map(|handoff| *handoff);
        if made {
            let committed = handoff.as_ref().map(|handoff| PathBuf::from(&handoff.tracker.raw_path));
            self.changes
                .borrow_mut()
                .commit(handoff, touched.into_iter().chain(committed));
        }
        Outcome {
            ending: Some(if made {
                ChangeEnding::Made
            } else {
                ChangeEnding::NothingChanged
            }),
            answer: ToolAnswer::Value(spelled(&result.model_output)),
        }
    }

    /// Writes down how a started change ended, and hands the program its answer.
    async fn finish(&self, asked: &AskedCall, context: &ToolContext, outcome: Outcome) -> InnerAnswer {
        let Outcome { ending, answer } = outcome;
        if let (Some(recorder), Some(ending)) = (self.machine.script_replay, ending) {
            recorder
                .change_ended(ScriptChangeEnd {
                    call: context.call_id.clone(),
                    ordinal: asked.ordinal,
                    ending,
                    answer: to_record(&answer),
                })
                .await;
        }
        let reason = match &answer {
            ToolAnswer::Refused(reason) => Some(reason.clone()),
            ToolAnswer::Value(_) => None,
        };
        // Last: until the journal has the ending, the change is still seen
        // through when the program stops waiting for it.
        self.changes.borrow_mut().end(asked.ordinal, ending, reason);
        InnerAnswer::of_change(answer)
    }
}

/// Runs `work`, whose own token is `stop`, and stops it when the turn is.
async fn stopping_with<T>(turn: &CancelToken, stop: &CancelToken, work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    let mut stopped = pin!(turn.cancelled());
    let mut watching = true;
    poll_fn(|task| {
        if watching && stopped.as_mut().poll(task).is_ready() {
            watching = false;
            stop.cancel();
        }
        work.as_mut().poll(task)
    })
    .await
}

/// Reads what became of a command that was started, and what the program is
/// told of it. Everything said here is cleared of secrets.
fn command_came_out(command: &ScriptCommand, ran: Result<ToolExecutionResult, ToolRunError>) -> Outcome {
    let told = |ending, reason: &str| Outcome {
        ending,
        answer: ToolAnswer::Refused(mask_secrets(reason).into_string()),
    };
    let result = match ran {
        Ok(result) if result.cancelled => return told(None, STOPPED_WHILE_RUNNING),
        Err(ToolRunError::Cancelled) => return told(None, STOPPED_WHILE_RUNNING),
        Ok(result) => result,
        Err(error) => return told(Some(ChangeEnding::Failed), &error.to_string()),
    };
    let Some(run) = result.command_run else {
        // Refused by the gate, which answers before anything runs, or failed
        // with nothing to say about how far it got.
        let ending = if result.denied || is_permission_denied(&result.model_output) {
            ChangeEnding::NothingChanged
        } else {
            ChangeEnding::Failed
        };
        return told(Some(ending), &result.model_output);
    };
    let problem = run.problem.as_deref().unwrap_or("no reason was given");
    match run.ending {
        CommandEnding::Exited(exit_code) => {
            let answer = CommandAnswer {
                exit_code,
                output: &run.output,
                truncated: run.truncated,
            };
            match serde_json::to_string(&answer) {
                Ok(json) => Outcome {
                    ending: Some(ChangeEnding::Exited(exit_code)),
                    answer: ToolAnswer::Value(json),
                },
                Err(error) => told(Some(ChangeEnding::Exited(exit_code)), &error.to_string()),
            }
        }
        CommandEnding::TimedOut => {
            let mut reason = format!(
                "the command timed out after {} seconds and was ended, with everything it had started. \
                 It may have taken effect.",
                command.timeout().as_secs_f64()
            );
            if !run.output.is_empty() {
                let end = clip_head_tail(&run.output, TIMED_OUT_OUTPUT_BYTES, |_| "\n...\n".to_owned());
                let _ = write!(reason, " It had printed:\n{}", end.text);
            }
            told(Some(ChangeEnding::TimedOut), &reason)
        }
        CommandEnding::NotStarted => told(
            Some(ChangeEnding::NothingChanged),
            &format!("the command could not start: {problem}"),
        ),
        CommandEnding::Unknown => told(
            Some(ChangeEnding::Failed),
            &format!("the command ended without a status, and may have taken effect: {problem}"),
        ),
    }
}

/// Offers a change to the handlers a direct call is offered to before it runs.
async fn offer_to_hooks(
    nested: NestedChanges<'_>,
    call: ToolCall,
    context: &ToolContext,
) -> Result<ToolCall, InnerAnswer> {
    let checkpoint = PreToolUseCheckpoint {
        turn: nested.turn,
        step: nested.step,
        call,
    };
    match prepare_tool_call(nested.lifecycle, &context.cancel, checkpoint).await {
        Ok(PreparedToolCall::Ready(call) | PreparedToolCall::ProviderExecuted(call)) => Ok(call),
        Ok(PreparedToolCall::Blocked { model_output, .. }) => Err(InnerAnswer::refused(model_output)),
        Err(TurnCancelledError) => Err(InnerAnswer::stopped()),
    }
}

/// `admitted`, unless its authority is one a program's call cannot carry.
///
/// Only a tool that runs commands for programs may spend a command's authority,
/// and it spends no other. Images are the model's to look at.
fn carried<'a>(admitted: Admitted<'a>, name: &str, runs_command: bool) -> Result<Admitted<'a>, InnerAnswer> {
    let carries = match admitted.authority {
        ToolExecutionAuthority::RunCommand(_) => runs_command,
        ToolExecutionAuthority::Ordinary
        | ToolExecutionAuthority::ScopedRead(_)
        | ToolExecutionAuthority::FileMutation(_) => !runs_command,
        ToolExecutionAuthority::VisionPaths(_) => false,
    };
    if carries {
        Ok(admitted)
    } else {
        Err(cannot_carry(name).into())
    }
}

/// What `call` is about to do to which file.
async fn described(
    tool: &dyn Tool,
    call: &ToolCall,
    change: &CallChange,
    context: &ToolContext,
) -> Result<FileChange, InnerAnswer> {
    if let Some(prepared) = change.prepared() {
        return Ok(FileChange::proven(prepared.targets()));
    }
    let arguments: serde_json::Value = serde_json::from_str(&call.arguments_json).unwrap_or_default();
    let kind = tool.declared_file_change();
    let named = kind.and_then(|kind| Some((kind, kind.paths(&arguments)?)));
    let Some((kind, paths)) = named else {
        return Err(InnerAnswer::invalid(format!(
            "{} was not told which file to change.",
            tool.spec().name
        )));
    };
    let exists = match (paths, context.primary_root()) {
        (trogonai_harness_contracts::ChangedPaths::One(path), Some(root)) => !matches!(
            context.host.files().metadata(&root.join(path)).await,
            Err(trogonai_harness_host::FsError::NotFound(_))
        ),
        _ => true,
    };
    Ok(FileChange::named(kind, paths, exists))
}

/// Whether a call that succeeded left the workspace any different.
fn made_something(tool: &dyn Tool, change: &CallChange, result: &ToolExecutionResult, touched: &[PathBuf]) -> bool {
    if let Some(prepared) = change.prepared() {
        // A lease that shows only a preview is reported as the host phrased it,
        // with no way to tell an unchanged file from a changed one.
        let opaque = prepared
            .retained()
            .is_some_and(|retained| retained.0.contents().is_none());
        return opaque || result.committed_file_handoff.is_some();
    }
    // A directory that was already there is a success that made nothing.
    !touched.is_empty()
        || tool.declared_file_change() != Some(trogonai_harness_contracts::FileChangeKind::CreateDirectory)
}
