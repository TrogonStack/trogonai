//! Where a turn ends because the gateway would not answer the request.

use trogonai_harness_gateway::capabilities::Capabilities;
use trogonai_harness_host::Clock;
use trogonai_harness_text::prefix_by_bytes;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::{CredentialSource, HttpStatus, TurnPresentationOutcome};

use crate::failure_diagnostic::HTTP_ERROR_DETAIL_MAX_BYTES;
use crate::finalization::{
    FailedAnswer, FailedTurnEnding, FinalizationError, PromptFinishTrace, PromptOutcome, ShownAnswer,
    TurnFinalizationGuard, finish_execution_only_failure_if_needed, finish_failed_answer,
};
use crate::gateway_step::payload_refusal_detail;
use crate::loop_state::CommonStopState;
use crate::runtime_deps::HttpFailureSink;
use crate::telemetry::TurnSummaryAccumulator;

use crate::constants::BLANK;

/// Everything ending a turn on a refused request needs.
pub struct HttpFailureSeams<'a, 'guard, 'trace> {
    /// The clock what the turn did is timed against.
    pub clock: &'a dyn Clock,
    /// Where the refusal is shown.
    pub errors: &'a dyn HttpFailureSink,
    /// The one thing allowed to end this turn.
    pub finalization: &'a mut TurnFinalizationGuard<'guard>,
    /// What the turn had settled on before the refusal.
    pub stop_state: &'a mut CommonStopState,
    /// What the turn cost.
    pub summary: &'a TurnSummaryAccumulator,
    /// Where the ending is written down.
    pub finish_trace: &'a mut PromptFinishTrace<'trace>,
}

/// The request the gateway would not answer, and what the turn had by then.
pub struct RefusedRequest<'a> {
    /// What the gateway answered instead of a completion.
    pub status: HttpStatus,
    /// Whatever body came back with it.
    pub body: Option<&'a str>,
    /// The model that was asked.
    pub model: &'a str,
    /// What is known about that model, which a size refusal is explained with.
    pub capabilities: &'a Capabilities,
    /// Which credential was asking.
    pub credential: Option<CredentialSource>,
    /// What the person asked for.
    pub user: UserTurn,
    /// The turn so far, which is where the record of what ran comes from.
    pub current_turn_messages: &'a [Message],
    /// What the refused attempt had streamed before it was refused.
    pub streamed_text: &'a str,
    /// What the refused answer itself carried, when it carried any.
    pub answer_content: Option<&'a str>,
}

/// Ends a turn the gateway refused, on whatever it had already shown.
///
/// The refusal is shown first, so the person reads why the turn stopped whichever way it ends.
///
/// # Errors
///
/// [`FinalizationError`] when what the turn did could not be read back, or when
/// the turn could not be ended.
pub async fn end_on_http_refusal(
    seams: HttpFailureSeams<'_, '_, '_>,
    refused: RefusedRequest<'_>,
) -> Result<(), FinalizationError> {
    let body = refused.body.unwrap_or_default().trim_matches(BLANK);
    let detail = payload_refusal_detail(
        refused.status,
        prefix_by_bytes(body, HTTP_ERROR_DETAIL_MAX_BYTES),
        refused.model,
        refused.capabilities,
    );
    seams
        .errors
        .push_http_error(refused.status, &detail, refused.credential)
        .await;

    let candidate = seams.stop_state.retained_candidate.clone();
    let partial = seams.stop_state.latest_partial.clone();
    let ending = FailedTurnEnding::of(ShownAnswer {
        retained_candidate: candidate.as_deref(),
        latest_partial: partial.as_deref(),
        streamed_text: refused.streamed_text,
        answer_content: refused.answer_content,
    });
    let failed = |assistant_text| FailedAnswer {
        user: refused.user,
        assistant_text,
        current_turn_messages: refused.current_turn_messages,
        trace_outcome: PromptOutcome::HttpError,
    };

    let assistant_text = match ending {
        FailedTurnEnding::Retained(shown) => Some(shown.latest_partial.unwrap_or_default().to_owned()),
        FailedTurnEnding::Partial(partial) => Some(partial.to_owned()),
        FailedTurnEnding::WhatItDid => None,
    };
    if let Some(assistant_text) = assistant_text {
        return finish_failed_answer(
            seams.finalization,
            seams.clock,
            seams.stop_state,
            seams.summary,
            seams.finish_trace,
            failed(assistant_text),
        )
        .await;
    }
    if finish_execution_only_failure_if_needed(
        seams.finalization,
        seams.clock,
        seams.stop_state,
        seams.summary,
        seams.finish_trace,
        failed(String::new()),
    )
    .await?
    {
        return Ok(());
    }
    seams
        .finalization
        .finish(TurnPresentationOutcome::Failed, None, None)
        .await?;
    seams.finish_trace.finish(PromptOutcome::HttpError);
    Ok(())
}

#[cfg(test)]
mod tests;
