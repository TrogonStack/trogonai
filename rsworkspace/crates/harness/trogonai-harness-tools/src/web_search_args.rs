//! What a `web_search` call has to say before anything is searched.
//!
//! What comes out is the [`Request`] the search contract already declares,
//! rather than a second shape of the same three fields that a later step would
//! have to copy across.

use trogonai_harness_contracts::ToolError;
use trogonai_harness_tooling::Request;

use crate::fs::{Fields, UnknownField};

mod constants;
pub use constants::{MIN_QUERY_CHARACTERS, WEB_SEARCH_RISK};

/// Reads a `web_search` call.
///
/// A query is measured in characters rather than bytes, so a two-character
/// query in a script that spends three bytes on each of them is as searchable
/// as any other.
pub fn decode(arguments: &serde_json::Value) -> Result<Request, ToolError> {
    let fields = Fields::of("web_search", arguments)?;
    fields.only(
        &["query", "allowed_domains", "blocked_domains"],
        UnknownField::NotSupported,
    )?;

    let query = fields.required_string("query")?;
    if query.chars().count() < MIN_QUERY_CHARACTERS {
        return Err(ToolError::InvalidArguments(
            "web_search field \"query\" must contain at least two characters".to_owned(),
        ));
    }

    let request = Request {
        query,
        allowed_domains: fields.optional_string_list("allowed_domains")?,
        blocked_domains: fields.optional_string_list("blocked_domains")?,
    };

    let filters = request.filters();
    if filters.allowed_domains && filters.blocked_domains {
        return Err(ToolError::InvalidArguments(
            "web_search accepts only one non-empty domain filter".to_owned(),
        ));
    }

    Ok(request)
}

#[cfg(test)]
mod tests;
