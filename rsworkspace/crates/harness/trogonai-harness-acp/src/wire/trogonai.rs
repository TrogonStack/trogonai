//! What trogonai adds on top of the protocol, read into values.
//!
//! Three things are not ACP: the `libtrogonai/*` methods, the members a
//! client may put under `_meta.trogonai` on a request the protocol does
//! define, and the `libtrogonai` capabilities it offers at `initialize`.
//! None belongs to a protocol revision, so their readers are kept apart from
//! the revision modules, in one place a rename of the extension surface would
//! have to touch.

/// The extension member `_meta.trogonai.<field>` of a request's params.
///
/// `None` unless params, `_meta` and `trogonai` are each a JSON object:
/// looking a member up in anything else finds nothing.
#[must_use]
pub fn meta_field<'params>(
    params: Option<&'params serde_json::Value>,
    field: &str,
) -> Option<&'params serde_json::Value> {
    params?.get("_meta")?.get("trogonai")?.get(field)
}

/// A client's `libtrogonai` capabilities: `_meta.libtrogonai` when present,
/// else the older top-level `libtrogonai`, never a merge of the two. See
/// `docs/reference/protocols.md`.
#[must_use]
pub fn libtrogonai_capabilities(
    capabilities: &serde_json::Map<String, serde_json::Value>,
) -> Option<&serde_json::Value> {
    capabilities
        .get("_meta")
        .and_then(|meta| meta.get("libtrogonai"))
        .or_else(|| capabilities.get("libtrogonai"))
}

mod constants;
pub use constants::OPERATION_ID;

/// Whether a prompt's params carry `_meta.trogonai.operationId`.
#[must_use]
pub fn carries_operation_id(params: Option<&serde_json::Value>) -> bool {
    meta_field(params, OPERATION_ID).is_some()
}

/// `libtrogonaiSessionId` params failed to parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Invalid libtrogonai params")]
pub struct InvalidLibtrogonaiParamsError;

/// The params object every libtrogonai kernel method requires.
///
/// # Errors
///
/// Returns [`InvalidLibtrogonaiParamsError`] when `params` is absent or not a JSON object.
pub fn parse_libtrogonai_params(
    params: Option<&serde_json::Value>,
) -> Result<&serde_json::Value, InvalidLibtrogonaiParamsError> {
    params
        .filter(|params| params.is_object())
        .ok_or(InvalidLibtrogonaiParamsError)
}

#[cfg(test)]
mod tests;
