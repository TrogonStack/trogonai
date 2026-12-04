//! Argument completion: what a server suggests while somebody is still typing.
//!
//! Nothing here talks to a server, so this compiles for
//! `wasm32-unknown-unknown` alongside the rest of the core.

use std::fmt::Write as _;

use serde_json::Value;

use crate::features::common;
use crate::number;

pub use crate::features::common::Protocol;

mod constants;
use constants::{TEXT_SERIALIZE_CANNOT_FAIL, WRITE_CANNOT_FAIL};

/// How much of a completion exchange this client is willing to read or send.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limits {
    /// How many suggestions one answer may carry.
    pub max_values: usize,
    /// Every suggestion of one answer together.
    pub max_total_value_bytes: usize,
    /// One suggestion, or one argument value.
    pub max_value_bytes: usize,
    /// One argument name.
    pub max_name_bytes: usize,
    /// The prompt name or resource template being completed.
    pub max_ref_bytes: usize,
    /// How many already-filled arguments may be sent as context.
    pub max_context_arguments: usize,
    /// Every context argument together.
    pub max_context_bytes: usize,
    /// The bounds shared with every other feature.
    pub common: common::Limits,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_values: 100,
            max_total_value_bytes: 64 * 1024,
            max_value_bytes: 4096,
            max_name_bytes: 256,
            max_ref_bytes: 64 * 1024,
            max_context_arguments: 128,
            max_context_bytes: 128 * 1024,
            common: common::Limits::default(),
        }
    }
}

/// Why a completion exchange was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Error {
    /// The prompt or template being completed is not named.
    #[error("the completion reference is not well-formed")]
    InvalidReference,
    /// The argument being completed is not named.
    #[error("the completion argument is not well-formed")]
    InvalidArgument,
    /// The already-filled arguments are not something to send.
    #[error("the completion context is not well-formed")]
    InvalidContext,
    /// The result is not the shape this method returns.
    #[error("the completion result is not well-formed")]
    InvalidResult,
    /// The answer carries more suggestions than this client will read.
    #[error("the completion carries too many values")]
    CompletionLimitExceeded,
    /// The answer carries more text than this client will read.
    #[error("the completion carries too much text")]
    CompletionByteLimitExceeded,
    /// The JSON-RPC envelope is not one.
    #[error("the response envelope is not well-formed")]
    InvalidEnvelope,
    /// The server answered with an error rather than a result.
    #[error("the server answered with a protocol error")]
    ProtocolFailure,
    /// The result names a `resultType` this client does not implement.
    #[error("the result type is not supported")]
    UnsupportedResultType,
    /// A content item is not one of the shapes a feature may carry.
    #[error("the content is not well-formed")]
    InvalidContent,
    /// Something exceeded one of the shared bounds.
    #[error("the response exceeds its limits")]
    MetadataLimitExceeded,
    /// The JSON nests deeper than anything here will walk.
    #[error("the response nests too deeply")]
    JsonDepthLimitExceeded,
    /// The round-trip requests attached to the result are not well-formed.
    #[error("the input requests are not well-formed")]
    InvalidInputRequired,
    /// The answers to those requests are not well-formed.
    #[error("the input responses are not well-formed")]
    InvalidInputResponses,
}

impl From<common::Error> for Error {
    fn from(error: common::Error) -> Self {
        match error {
            common::Error::InvalidEnvelope => Self::InvalidEnvelope,
            common::Error::ProtocolFailure => Self::ProtocolFailure,
            common::Error::InvalidResult => Self::InvalidResult,
            common::Error::UnsupportedResultType => Self::UnsupportedResultType,
            common::Error::InvalidContent => Self::InvalidContent,
            common::Error::MetadataLimitExceeded => Self::MetadataLimitExceeded,
            common::Error::JsonDepthLimitExceeded => Self::JsonDepthLimitExceeded,
            common::Error::InvalidInputRequired => Self::InvalidInputRequired,
            common::Error::InvalidInputResponses => Self::InvalidInputResponses,
        }
    }
}

/// What is being completed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reference<'reference> {
    /// An argument of a named prompt.
    Prompt(&'reference str),
    /// A variable of a resource template.
    ResourceTemplate(&'reference str),
}

impl Reference<'_> {
    const fn text(&self) -> &str {
        match self {
            Self::Prompt(name) => name,
            Self::ResourceTemplate(uri) => uri,
        }
    }
}

/// One argument, either the one being completed or one already filled in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Argument<'argument> {
    /// What the argument is called.
    pub name: &'argument str,
    /// What has been typed into it so far.
    pub value: &'argument str,
}

/// What a server suggests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompletionResult {
    /// The suggestions, in the order the server ranked them.
    pub values: Vec<String>,
    /// How many the server has altogether, when it said.
    pub total: Option<u64>,
    /// Whether there are more than it sent, when it said.
    pub has_more: Option<bool>,
}

/// Reads a `completion/complete` answer.
///
/// # Errors
///
/// [`Error::CompletionLimitExceeded`] and [`Error::CompletionByteLimitExceeded`]
/// for an answer larger than `limits`, [`Error::ProtocolFailure`] when the
/// server answered with an error, and [`Error::InvalidResult`] for everything
/// else that is not this answer.
pub fn parse_result(response: &str, protocol: Protocol, limits: &Limits) -> Result<CompletionResult, Error> {
    let parsed = common::parse_envelope(response, &limits.common)?;
    let result = common::complete_result(&parsed, protocol).map_err(map_common_result_error)?;
    let Some(completion) = result.get("completion").and_then(Value::as_object) else {
        return Err(Error::InvalidResult);
    };
    let Some(values_value) = completion.get("values") else {
        return Err(Error::InvalidResult);
    };
    let Some(items) = values_value.as_array() else {
        return Err(Error::CompletionLimitExceeded);
    };
    if items.len() > limits.max_values {
        return Err(Error::CompletionLimitExceeded);
    }
    let mut values = Vec::with_capacity(items.len());
    let mut total_bytes: usize = 0;
    for value in items {
        let readable = value.as_str().filter(|text| text.len() <= limits.max_value_bytes);
        let Some(text) = readable else {
            return Err(Error::CompletionByteLimitExceeded);
        };
        total_bytes = total_bytes
            .checked_add(text.len())
            .ok_or(Error::CompletionByteLimitExceeded)?;
        if total_bytes > limits.max_total_value_bytes {
            return Err(Error::CompletionByteLimitExceeded);
        }
        values.push(text.to_owned());
    }
    let total = match completion.get("total") {
        Some(value) => Some(non_negative_u64(value).ok_or(Error::InvalidResult)?),
        None => None,
    };
    let has_more = match completion.get("hasMore") {
        Some(value) => Some(value.as_bool().ok_or(Error::InvalidResult)?),
        None => None,
    };
    Ok(CompletionResult {
        values,
        total,
        has_more,
    })
}

/// Writes a `completion/complete` request.
///
/// `modern_metadata_json` is the `_meta` object the current protocol attaches
/// to every request; it is ignored on the legacy protocol, which has no place
/// to put it.
///
/// # Errors
///
/// [`Error::InvalidReference`] and [`Error::InvalidArgument`] for a request
/// nobody could answer, and [`Error::InvalidContext`] when the already-filled
/// arguments repeat a name or are larger than `limits`.
pub fn build_request(
    request_id: u64,
    protocol: Protocol,
    reference: Reference<'_>,
    argument: Argument<'_>,
    context_arguments: &[Argument<'_>],
    limits: &Limits,
    modern_metadata_json: &str,
) -> Result<String, Error> {
    validate_reference(reference, limits)?;
    validate_argument(argument, limits)?;
    if context_arguments.len() > limits.max_context_arguments {
        return Err(Error::InvalidContext);
    }
    let mut context_bytes: usize = 0;
    for (index, item) in context_arguments.iter().enumerate() {
        validate_argument(*item, limits)?;
        context_bytes = context_bytes
            .checked_add(item.name.len())
            .and_then(|bytes| bytes.checked_add(item.value.len()))
            .ok_or(Error::InvalidContext)?;
        if context_bytes > limits.max_context_bytes {
            return Err(Error::InvalidContext);
        }
        if context_arguments[..index]
            .iter()
            .any(|previous| previous.name == item.name)
        {
            return Err(Error::InvalidContext);
        }
    }

    let mut out = String::new();
    write!(
        out,
        "{{\"jsonrpc\":\"2.0\",\"id\":{request_id},\"method\":\"completion/complete\",\"params\":{{"
    )
    .expect(WRITE_CANNOT_FAIL);
    if protocol == Protocol::Modern {
        out.push_str("\"_meta\":");
        out.push_str(modern_metadata_json);
        out.push(',');
    }
    out.push_str("\"ref\":{");
    match reference {
        Reference::Prompt(name) => {
            out.push_str("\"type\":\"ref/prompt\",\"name\":");
            push_json_string(&mut out, name);
        }
        Reference::ResourceTemplate(uri) => {
            out.push_str("\"type\":\"ref/resource\",\"uri\":");
            push_json_string(&mut out, uri);
        }
    }
    out.push_str("},\"argument\":{\"name\":");
    push_json_string(&mut out, argument.name);
    out.push_str(",\"value\":");
    push_json_string(&mut out, argument.value);
    out.push('}');
    if !context_arguments.is_empty() {
        out.push_str(",\"context\":{\"arguments\":{");
        for (index, item) in context_arguments.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            push_json_string(&mut out, item.name);
            out.push(':');
            push_json_string(&mut out, item.value);
        }
        out.push_str("}}");
    }
    out.push_str("}}");
    Ok(out)
}

fn validate_reference(reference: Reference<'_>, limits: &Limits) -> Result<(), Error> {
    let value = reference.text();
    if value.is_empty() || value.len() > limits.max_ref_bytes {
        return Err(Error::InvalidReference);
    }
    Ok(())
}

fn validate_argument(argument: Argument<'_>, limits: &Limits) -> Result<(), Error> {
    if argument.name.is_empty()
        || argument.name.len() > limits.max_name_bytes
        || argument.value.len() > limits.max_value_bytes
    {
        return Err(Error::InvalidArgument);
    }
    Ok(())
}

fn map_common_result_error(error: common::Error) -> Error {
    match error {
        common::Error::ProtocolFailure => Error::ProtocolFailure,
        _ => Error::InvalidResult,
    }
}

fn non_negative_u64(value: &Value) -> Option<u64> {
    number::from_value(value, &number::Limits::default())
        .ok()
        .flatten()
        .and_then(|number| number.to_non_negative_usize())
        .and_then(|count| u64::try_from(count).ok())
}

fn push_json_string(out: &mut String, value: &str) {
    out.push_str(&serde_json::to_string(value).expect(TEXT_SERIALIZE_CANNOT_FAIL));
}

#[cfg(test)]
mod tests;
