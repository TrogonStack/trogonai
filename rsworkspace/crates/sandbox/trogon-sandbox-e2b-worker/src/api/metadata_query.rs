use std::collections::BTreeMap;

use url::form_urlencoded::{Serializer, byte_serialize};

use super::constants::{LIST_PAGE_LIMIT, LISTED_STATES};

/// The `metadata` query value that filters a sandbox list by every entry of `filter`.
///
/// E2B unescapes this value once as a whole and then each key and value again, on top of the usual query decoding,
/// so each key and value is escaped twice here before the whole value is escaped as a query parameter. This is what
/// the E2B JavaScript SDK sends.
pub(super) fn metadata_query(filter: &BTreeMap<String, String>) -> String {
    filter
        .iter()
        .map(|(key, value)| format!("{}={}", escape_twice(key), escape_twice(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Path and query of one `GET /v2/sandboxes` page of running and paused sandboxes that match `metadata`.
pub(super) fn list_sandboxes_path(metadata: &str, next_token: Option<&str>) -> String {
    let mut query = Serializer::new(String::new());
    query
        .append_pair("metadata", metadata)
        .append_pair("state", LISTED_STATES)
        .append_pair("limit", &LIST_PAGE_LIMIT.to_string());
    if let Some(token) = next_token {
        query.append_pair("nextToken", token);
    }
    format!("/v2/sandboxes?{}", query.finish())
}

fn escape_twice(value: &str) -> String {
    let once: String = byte_serialize(value.as_bytes()).collect();
    byte_serialize(once.as_bytes()).collect()
}
