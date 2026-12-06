//! Closing the rows a stopped turn left standing.

use trogonai_harness_types::ToolCall;

use crate::lifecycle::PreparedToolCall;
use crate::provider_calls::provider_executed_result;
use crate::runtime_execution_memory::{merge_tool_result_memory, prepare_tool_model_output};
use crate::runtime_preparation::prepared_terminal_model_output;
use crate::tool_batch::{BatchCall, OutputPreparation};
use crate::tool_contracts::{ToolExecutionResult, ToolExecutionStatus};
use crate::tool_preparation::{Preparation, PreparedCalls, ToolStatus};
use crate::tool_presentation::{
    AuthoritativeStart, DeniedStatusLabel, ExecutedRow, LifecycleDeliveryFailedError, ProvisionalToolStatuses,
    StatusRowContext,
};

/// One call a stopped turn still owes a row ending, and what it has to show.
///
/// A call with nothing to show was never run, which is what the row is closed
/// under.
#[derive(Debug)]
pub struct CancelledCall {
    call: ToolCall,
    result: Option<ToolExecutionResult>,
}

impl CancelledCall {
    /// A call the turn had accepted but never got as far as classifying.
    ///
    /// The provider may still have run it, in which case its answer arrived
    /// with it and that is what the row shows.
    #[must_use]
    pub fn pending(call: &ToolCall) -> Self {
        Self {
            result: provider_executed_result(call),
            call: call.clone(),
        }
    }

    /// A call the turn had prepared, read against its classification.
    fn prepared(prepared: &PreparedToolCall, preparation: Option<&Preparation>) -> Self {
        let call = prepared.call();
        let result = match prepared {
            PreparedToolCall::Blocked { model_output, .. } => Some(ToolExecutionResult {
                status: ToolExecutionStatus::Failure,
                ..ToolExecutionResult::success(model_output.clone())
            }),
            PreparedToolCall::ProviderExecuted(_) => provider_executed_result(call),
            PreparedToolCall::Ready(_) => match preparation {
                Some(Preparation::Terminal(terminal)) => Some(ToolExecutionResult {
                    status: match terminal.status {
                        ToolStatus::Success => ToolExecutionStatus::Success,
                        ToolStatus::Failure => ToolExecutionStatus::Failure,
                    },
                    ..ToolExecutionResult::success(prepared_terminal_model_output(call, terminal).into_owned())
                }),
                None | Some(Preparation::Candidate(_)) => None,
            },
        };
        Self {
            call: call.clone(),
            result,
        }
    }

    /// The row this call is closed through.
    fn row(&self) -> BatchCall<'_> {
        BatchCall {
            call: &self.call,
            precomputed: self.result.as_ref(),
            start: AuthoritativeStart::Withheld,
            settled: false,
        }
    }
}

/// What a batch the turn had prepared owes the person, once the turn is stopped.
#[must_use]
pub fn cancelled_prepared_calls(
    prepared: &[PreparedToolCall],
    preparations: Option<&PreparedCalls>,
) -> Vec<CancelledCall> {
    prepared
        .iter()
        .enumerate()
        .map(|(index, one)| CancelledCall::prepared(one, preparations.and_then(|calls| calls.get(index))))
        .collect()
}

/// Closes the rows of a stopped batch of calls.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when an ending could not be published,
/// leaving the rest of the batch's rows standing: the turn is over either way.
pub fn finish_cancelled_calls(
    statuses: &mut ProvisionalToolStatuses,
    rows: &StatusRowContext<'_>,
    preparation: OutputPreparation,
    calls: &[CancelledCall],
) -> Result<(), LifecycleDeliveryFailedError> {
    let batch: Vec<BatchCall<'_>> = calls.iter().map(CancelledCall::row).collect();
    finish_pending_parallel_cancelled(statuses, rows, preparation, &batch)
}

/// Closes the rows a stopped batch of parallel calls left standing.
///
/// A call whose row this step has already closed is left alone, and a call that
/// came back before the stop is closed with what it produced rather than as
/// cancelled: it did run, and the person watched it run.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when an ending could not be published,
/// leaving the rest of the batch's rows standing: the turn is over either way.
pub fn finish_pending_parallel_cancelled(
    statuses: &mut ProvisionalToolStatuses,
    rows: &StatusRowContext<'_>,
    preparation: OutputPreparation,
    calls: &[BatchCall<'_>],
) -> Result<(), LifecycleDeliveryFailedError> {
    for entry in calls {
        if entry.settled {
            continue;
        }
        let Some(execution) = entry.precomputed else {
            statuses.finish_denied_call(rows, entry.call, entry.start, None, &DeniedStatusLabel::Cancelled)?;
            continue;
        };
        let prepared = prepare_tool_model_output(
            preparation.store_available,
            preparation.limit,
            entry.call,
            &execution.model_output,
        );
        let memory = merge_tool_result_memory(prepared.memory().clone(), execution.tool_result_memory.as_ref());
        statuses.finish_executed_call(
            rows,
            entry.call,
            entry.start,
            None,
            ExecutedRow {
                result: execution,
                safe_result: prepared.model_output(),
                result_memory: memory,
                diff_entry: None,
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
