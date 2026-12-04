//! Reading the pages a backend says it found.
//!
//! Two backends answer in two shapes, and neither is promised: the array of
//! results may be the whole body or may be under any of four names, a result
//! may call its address `url` or `link` and its title `title` or `name`, and a
//! result may be none of those things. So nothing here refuses a body. A shape
//! that is not recognised is no results, and a result that is not recognised is
//! skipped, because a search that found four pages and one advertisement should
//! answer with four pages.
//!
//! The one thing that is checked rather than accepted is the address, because
//! it is shown to a person as a citation and it is shown as the page's own
//! claim about itself. A citation carrying credentials, control characters or a
//! scheme that is not the web is dropped rather than rendered.

use serde_json::{Map, Value};

use crate::web_search_contract::Source;

mod constants;
use constants::{RESULT_KEYS, TITLE_KEYS, URL_KEYS};

/// A search result that was not JSON at all.
///
/// Distinct from a body that parses into a shape holding no results. The
/// second is a search that found nothing, which is an answer; the first is a
/// backend that did not answer, and the two are not told to a person the same
/// way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("the result was not JSON")]
pub struct UnreadableSearchResultError;
/// Former name of [`UnreadableSearchResultError`].
pub type UnreadableSearchResult = UnreadableSearchResultError;

/// The pages in `body`, at most `max_results` of them.
///
/// A body whose shape holds no result array is no pages rather than a failure:
/// the search ran, and what came back was not something to cite.
///
/// # Errors
///
/// [`UnreadableSearchResultError`] when `body` is not JSON.
pub fn parse_search_hits(body: &str, max_results: u8) -> Result<Vec<Source>, UnreadableSearchResultError> {
    let value = serde_json::from_str::<Value>(body).map_err(|_| UnreadableSearchResultError)?;
    let Some(values) = search_result_values(&value) else {
        return Ok(Vec::new());
    };
    Ok(values
        .iter()
        .filter_map(decode_search_hit)
        .take(usize::from(max_results))
        .collect())
}

/// The result array, wherever in the answer it turned out to be.
fn search_result_values(value: &Value) -> Option<&Vec<Value>> {
    match value {
        Value::Array(values) => Some(values),
        Value::Object(object) => RESULT_KEYS
            .iter()
            .filter_map(|name| object.get(*name))
            .find_map(search_result_values),
        _ => None,
    }
}

/// One page, if this is one.
fn decode_search_hit(value: &Value) -> Option<Source> {
    let object = value.as_object()?;
    let url = string_field(object, &URL_KEYS)?;
    if !is_safe_citation_url(url) {
        return None;
    }
    Some(Source {
        title: string_field(object, &TITLE_KEYS).unwrap_or(url).to_owned(),
        url: url.to_owned(),
    })
}

/// Whether this address may be shown to a person as a citation.
///
/// It has to be `http` or `https`, it has to name a host, that host may not
/// carry credentials, and nothing anywhere in it may be a control character or
/// whitespace, which is what a link that renders as one thing and goes to
/// another is built out of.
#[must_use]
pub fn is_safe_citation_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) else {
        return false;
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    !authority.bytes().any(unprintable) && !path.bytes().any(unprintable)
}

/// Whether a byte is one a rendered address may not contain.
fn unprintable(byte: u8) -> bool {
    byte < 0x20 || byte == 0x7f || byte.is_ascii_whitespace()
}

/// The first of `names` this object answers with a string.
fn string_field<'v>(object: &'v Map<String, Value>, names: &[&str]) -> Option<&'v str> {
    names.iter().find_map(|name| object.get(*name).and_then(Value::as_str))
}

#[cfg(test)]
mod tests;
