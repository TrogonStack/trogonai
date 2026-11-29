//! What an interrupted code-mode program had done, kept in the turn's recovery
//! checkpoint.
//!
//! Before a turn's calls run, the checkpoint answers each of them with
//! [`INTERRUPTED_TOOL_OUTPUT`]: a process that dies while they run leaves that
//! record, and a resumed session tells the model each call may have executed
//! and was not run again. For `mcp_run_script` that is the whole program,
//! which may have made twenty calls of its own.
//!
//! [`ScriptProgress`] keeps that answer exact instead. Each inner call is
//! written into it as it starts and again as it finishes, so a session resumed
//! after a crash tells the model which calls finished and how, which one was
//! still running and may have executed, and that the program went no further.
//! Nothing is run again: this only changes what the model is told, and the
//! checkpoint written after the program ends replaces it as before.
//!
//! It is for hosts whose checkpoint is the only record of a turn's calls. A
//! host that journals tool intent records the program itself
//! ([`crate::script_run::ScriptReplayJournal`] on its journal).

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;

use async_trait::async_trait;
use trogonai_harness_session::{INTERRUPTED_TOOL_OUTPUT, RecoveryCheckpointDisposition};
use trogonai_harness_types::ToolCallId;
use trogonai_harness_types::persisted_result::PersistedToolStatus;

use crate::portable_journal::{RecordedAnswer, ScriptAnswer, ScriptRecord, ScriptStart};
use crate::runtime_deps::RecoveryCheckpointStore;
use crate::script_run::ScriptReplayJournal;

use crate::constants::HEAD;

/// Keeps the recovery checkpoint's answer for each running program exact.
///
/// One lives for one dispatched call; the program it records is the one that
/// call runs.
pub struct ScriptProgress<'s> {
    store: &'s dyn RecoveryCheckpointStore,
    runs: RefCell<HashMap<ToolCallId, Run>>,
}

/// What one program has asked for so far.
#[derive(Default)]
struct Run {
    /// Its tool calls, in the order they started.
    calls: Vec<Call>,
    /// Catalogue lookups it was answered, which do nothing.
    lookups: usize,
}

struct Call {
    ordinal: u32,
    tool: String,
    outcome: Option<Outcome>,
}

#[derive(Clone, Copy)]
enum Outcome {
    Answered,
    Refused,
}

impl<'s> ScriptProgress<'s> {
    /// Progress written into whatever checkpoint `store` keeps.
    #[must_use]
    pub fn new(store: &'s dyn RecoveryCheckpointStore) -> Self {
        Self {
            store,
            runs: RefCell::new(HashMap::new()),
        }
    }

    /// Replaces the checkpoint's answer for `call` with what its program has
    /// done so far.
    ///
    /// Best effort, like the checkpoint it refines: a store that cannot read
    /// its checkpoint back, or keeps none, or one whose answer for `call` is no
    /// longer the interrupted one (the call finished and was written down),
    /// is left as it is.
    async fn write(&self, call: &ToolCallId) {
        let Some(account) = self.runs.borrow().get(call).map(account) else {
            return;
        };
        let Some(mut checkpoint) = self.store.current().await else {
            return;
        };
        if checkpoint.disposition != RecoveryCheckpointDisposition::Continuable {
            return;
        }
        let Some(result) = checkpoint
            .execution
            .tool_steps
            .iter_mut()
            .rev()
            .flat_map(|step| step.tool_results.iter_mut())
            .find(|result| &result.call == call)
        else {
            return;
        };
        if result.output != INTERRUPTED_TOOL_OUTPUT && !result.output.starts_with(HEAD) {
            return;
        }
        if result.output == account {
            return;
        }
        result.output = account;
        result.status = PersistedToolStatus::Failure;
        let _ = self.store.set(checkpoint).await;
    }
}

#[async_trait(?Send)]
impl ScriptReplayJournal for ScriptProgress<'_> {
    /// Nothing: this host never reruns a call, so no program is replayed.
    async fn recorded(&self, _call: &ToolCallId) -> Option<ScriptRecord> {
        None
    }

    async fn started(&self, start: ScriptStart) {
        self.runs.borrow_mut().insert(start.call, Run::default());
    }

    async fn call_starting(&self, call: &ToolCallId, ordinal: u32, tool: &str) {
        {
            let mut runs = self.runs.borrow_mut();
            let run = runs.entry(call.clone()).or_default();
            run.calls.push(Call {
                ordinal,
                tool: tool.to_owned(),
                outcome: None,
            });
        }
        self.write(call).await;
    }

    async fn answered(&self, answer: ScriptAnswer) {
        let outcome = match answer.answer {
            RecordedAnswer::Value(_) => Outcome::Answered,
            RecordedAnswer::Refused(_) => Outcome::Refused,
        };
        let changed = {
            let mut runs = self.runs.borrow_mut();
            let run = runs.entry(answer.call.clone()).or_default();
            match run.calls.iter_mut().find(|call| call.ordinal == answer.ordinal) {
                Some(call) => {
                    call.outcome = Some(outcome);
                    true
                }
                // A request that never started as a call is a lookup. It did
                // nothing, so it waits to be counted in the next write.
                None => {
                    run.lookups += 1;
                    false
                }
            }
        };
        if changed {
            self.write(&answer.call).await;
        }
    }
}

/// The answer a resumed session shows the model for an interrupted program.
fn account(run: &Run) -> String {
    let mut text = String::from(HEAD);
    let running = run.calls.iter().filter(|call| call.outcome.is_none()).count();
    if run.calls.is_empty() {
        text.push_str("\nThe script had made no tool calls");
    } else {
        let _ = write!(
            text,
            "\nThe script had made {} tool call{}",
            run.calls.len(),
            plural(run.calls.len())
        );
    }
    if run.lookups > 0 {
        let _ = write!(text, " and {} catalogue lookup{}", run.lookups, plural(run.lookups));
    }
    text.push_str(if run.calls.is_empty() { "." } else { ":" });
    for call in &run.calls {
        let _ = write!(
            text,
            "\n- {}: {}",
            call.tool,
            match call.outcome {
                Some(Outcome::Answered) => "finished",
                Some(Outcome::Refused) => "refused",
                None => "still running when the session stopped; it may have executed",
            }
        );
    }
    text.push('\n');
    text.push_str(if running == 0 {
        "No call was running when the session stopped, and the script's result was not kept."
    } else {
        "Calls the script would have made after these never started."
    });
    text
}

const fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests;
