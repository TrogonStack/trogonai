//! Turning one private worker's completion into a search answer.
//!
//! The worker that runs a web search is a model turn like any other, and what
//! comes back is a [`ProviderCompletion`]. Nothing here trusts it. A completion
//! whose tool calls are inadmissible, or which carries a call the runtime did not ask
//! for, or two of them, becomes an [`ResultItem::ErrorText`] the model can read
//! rather than pages a person would be shown as citations.

use trogonai_harness_types::{
    FinishReason, IdentityField, Provenance, ProviderCompletion, ProviderResultFault, ToolAdmission, ToolUsage,
};

use crate::web_search_backends::{UnknownSearchBackendError, selected_tool_name};
use crate::web_search_contract::{ProviderRequest, ProviderResponse, ResultItem, SearchBlock, TerminalIncomplete};
use crate::web_search_hits::parse_search_hits;

mod constants;
use constants::{
    DUPLICATE_IDENTITY, MALFORMED_ARGUMENTS, MISSING_FINISH, MULTIPLE_CALLS, NO_CALL, REPORTED_FAILURE, STOPPED_EARLY,
    UNEXPECTED_CALL,
};

/// Reads `completion` as the answer to `request`.
///
/// # Errors
///
/// [`UnknownSearchBackendError`] when the request names a backend the runtime does not have a
/// tool name for, which is the one thing that makes the completion unreadable
/// rather than merely bad: without the expected name there is no question to
/// ask of the calls it carries.
pub fn normalize_completion(
    request: &ProviderRequest,
    completion: &ProviderCompletion,
) -> Result<ProviderResponse, UnknownSearchBackendError> {
    let mut content = Vec::new();
    let mut search_requests = 0;

    if let Some(refusal) = inadmissible(completion) {
        content.push(ResultItem::ErrorText(refusal));
    } else {
        let expected = selected_tool_name(&request.backend)?;
        match sole_provider_call(completion, expected) {
            Err(complaint) => content.push(ResultItem::ErrorText(complaint.to_owned())),
            Ok(None) => content.push(ResultItem::ErrorText(NO_CALL.to_owned())),
            Ok(Some((id, result))) => {
                search_requests += 1;
                content.push(searched(request, id, result));
            }
        }
    }

    if let Some(incomplete) = stopped_short(completion) {
        content.push(ResultItem::TerminalIncomplete(incomplete));
    }

    Ok(ProviderResponse {
        content,
        stop_reason: completion.finish_reason.map(|reason| reason.label().to_owned()),
        usage: Some(ToolUsage {
            input_tokens: completion.usage.input_tokens.unwrap_or(0),
            output_tokens: completion.usage.output_tokens.unwrap_or(0),
            web_search_requests: search_requests,
        }),
    })
}

/// Why these tool calls may not be acted on, in words the model reads.
///
/// [`ToolCall`]: trogonai_harness_types::ToolCall
fn inadmissible(completion: &ProviderCompletion) -> Option<String> {
    match completion.tool_admission() {
        ToolAdmission::Admitted => None,
        ToolAdmission::RejectedDuplicateIdentity => Some(DUPLICATE_IDENTITY.to_owned()),
        ToolAdmission::RejectedProviderArguments => Some(MALFORMED_ARGUMENTS.to_owned()),
        ToolAdmission::RejectedProviderResult(fault) => Some(malformed_result(fault)),
        ToolAdmission::RejectedUnstorableIdentity(field) => Some(unstorable_identity(field)),
    }
}

/// Names the identifier a conversation record could not hold.
fn unstorable_identity(field: IdentityField) -> String {
    format!(
        "provider search tool identity cannot be stored ({}: too_long)",
        field.label()
    )
}

/// Names the decoder's finding in the sentence the model is shown.
fn malformed_result(fault: ProviderResultFault) -> String {
    format!("provider search result identity is malformed ({})", fault.label())
}

/// The one provider-executed call to `expected`, and what it returned.
///
/// A completion carrying no calls at all is `Ok(None)`: it is a worker that did
/// not search, which the caller words differently from one that searched wrongly.
///
/// [`Provenance::ProviderExecuted`] carries the result, so that call cannot be built; the
/// payload decoder reports the same wire shape as [`ProviderResultFault::MissingResult`] and
/// admission refuses it before this is asked.
fn sole_provider_call<'turn>(
    completion: &'turn ProviderCompletion,
    expected: &str,
) -> Result<Option<(&'turn str, &'turn str)>, &'static str> {
    let mut found = None;
    for call in &completion.tool_calls {
        let Provenance::ProviderExecuted { result } = &call.provenance else {
            return Err(UNEXPECTED_CALL);
        };
        if call.name.as_str() != expected {
            return Err(UNEXPECTED_CALL);
        }
        if found.is_some() {
            return Err(MULTIPLE_CALLS);
        }
        found = Some((call.id.as_str(), result.as_str()));
    }
    Ok(found)
}

/// The pages that call found, or why they could not be read.
fn searched(request: &ProviderRequest, id: &str, result: &str) -> ResultItem {
    match parse_search_hits(result, request.budget.max_results) {
        Ok(hits) => ResultItem::Search(SearchBlock {
            tool_use_id: id.to_owned(),
            content: hits,
        }),
        Err(error) => ResultItem::ErrorText(format!("provider search result decode failed: {error}")),
    }
}

/// How the worker stopped, when stopping is itself the news.
///
/// A stream that ended without a finish reason is not the same as one that said
/// it failed, and neither is a completion: the first is the runtime losing the worker
/// mid-answer, so the runtime supplies the reason nobody sent.
fn stopped_short(completion: &ProviderCompletion) -> Option<TerminalIncomplete> {
    match completion.finish_reason {
        None => Some(TerminalIncomplete {
            stop_reason: MISSING_FINISH.to_owned(),
            message: STOPPED_EARLY.to_owned(),
        }),
        Some(reason @ (FinishReason::ProviderError | FinishReason::ContentFilter)) => Some(TerminalIncomplete {
            stop_reason: reason.label().to_owned(),
            message: REPORTED_FAILURE.to_owned(),
        }),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests;
