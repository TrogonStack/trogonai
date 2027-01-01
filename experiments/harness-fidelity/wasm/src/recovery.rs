//! Resume only at the verified boundary of the three-call configuration trial.
//! The portable journal owns progress. The retained file alone cannot authorize
//! a jump to the scripted provider's final answer.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use trogonai_harness_agent::portable_journal::JournalState;
use trogonai_harness_session::RecoveryCheckpointDisposition;
use trogonai_harness_types::{
    PersistedToolStatus, execution::ExecutionMemory, history::HistoryTurn,
};

use crate::TASK;

pub const FINAL_STEP: u32 = 3;

fn verified(execution: &ExecutionMemory) -> Result<u32> {
    let steps = &execution.tool_steps;
    let count = u32::try_from(steps.len())?;
    ensure!(count == FINAL_STEP, "incomplete tool journal");
    for (index, (step, name)) in steps.iter().zip(["read", "edit", "bash"]).enumerate() {
        let ([call], [result]) = (step.tool_calls.as_slice(), step.tool_results.as_slice()) else {
            anyhow::bail!("expected one recorded result per call");
        };
        ensure!(
            call.id.as_str() == format!("action-{index}")
                && call.name.as_str() == name
                && result.call == call.id
                && result.tool_name == call.name
                && result.status == PersistedToolStatus::Success,
            "unverified tool result"
        );
        let args: Value = serde_json::from_str(&call.arguments_json)?;
        if name == "bash" {
            ensure!(
                args["command"]
                    == "grep -Fx 'port=8080' app.conf && grep -Fx 'debug=false' app.conf"
                    && result.output.contains("port=8080\ndebug=false"),
                "missing recorded verification"
            );
        } else {
            ensure!(args["path"] == "app.conf", "wrong file in journal");
        }
    }
    Ok(count)
}

pub fn interrupted(state: &JournalState) -> Result<u32> {
    let open = state.open_turn().context("no interrupted turn")?;
    ensure!(
        state.history().is_empty()
            && state.inputs().len() == 1
            && open.ambiguous_calls().next().is_none()
            && !open.is_yielded(),
        "unexpected or ambiguous journal progress"
    );
    let saved = open.resume_checkpoint();
    ensure!(
        saved.turn_id.get() == 1
            && saved.user.text == TASK
            && saved.disposition == RecoveryCheckpointDisposition::Continuable,
        "unexpected interrupted task"
    );
    verified(&saved.execution)
}

pub fn finished(state: &JournalState, answer: &str) -> Result<()> {
    let [HistoryTurn::Assistant(turn)] = state.history() else {
        anyhow::bail!("expected one completed journal turn");
    };
    ensure!(
        state.open_turn().is_none()
            && state.inputs().len() == 1
            && turn.user.text == TASK
            && !answer.is_empty()
            && turn.assistant == answer,
        "recovery did not finish the original task"
    );
    verified(&turn.execution)?;
    Ok(())
}
