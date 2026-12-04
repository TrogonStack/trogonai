//! Identity and canonical fingerprints for `session/prompt`.

use serde_json::Value;
use trogonai_harness_contracts::{OperationId, PermissionMode};
use trogonai_harness_types::{ContentHash, ContentHasher, ModeId};

use crate::wire::ProtocolVersion;
use crate::wire::trogonai::{OPERATION_ID, meta_field};

mod constants;
use constants::MAX_IDEMPOTENCY_KEY_CHARS;

/// Identity and canonical input retained for one prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptOperation {
    /// Stable caller key.
    pub id: OperationId,
    /// Digest of request and captured turn policy.
    pub fingerprint: ContentHash,
}

/// The operation a prompt from a client speaking `version` names, if it
/// names one.
///
/// Version 1 has no such member, so this agent reads its own
/// `_meta.trogonai.operationId`. Version 2 has `idempotencyKey`: an opaque,
/// case-sensitive string of 1 to 255 characters, any of them allowed. An
/// operation id refuses whitespace and has a byte limit, so a key is named by
/// a digest of it instead, which also keeps the two revisions' names apart.
///
/// # Errors
///
/// The message the client is told when the member is present but malformed.
/// Version 2 requires that: a bad key is refused, not read as no key.
pub fn prompt_operation_id(
    version: ProtocolVersion,
    params: Option<&Value>,
) -> Result<Option<OperationId>, &'static str> {
    match version {
        ProtocolVersion::V1 => {
            let Some(raw) = meta_field(params, OPERATION_ID) else {
                return Ok(None);
            };
            OperationId::new(raw.as_str().ok_or("operationId must be a string")?)
                .map(Some)
                .map_err(|_| "operationId is invalid")
        }
        ProtocolVersion::V2 => {
            let Some(raw) = params
                .and_then(|params| params.get("idempotencyKey"))
                .filter(|raw| !raw.is_null())
            else {
                return Ok(None);
            };
            let key = raw
                .as_str()
                .filter(|key| !key.is_empty() && key.chars().count() <= MAX_IDEMPOTENCY_KEY_CHARS)
                .ok_or("idempotencyKey must be a string of 1 to 255 characters")?;
            let mut hasher = ContentHasher::new();
            hasher.update(b"trogonai.acp.idempotency-key.v2\0");
            hasher.update(key.as_bytes());
            OperationId::new(format!("v2:{}", hasher.finish()))
                .map(Some)
                .map_err(|_| "idempotencyKey is invalid")
        }
    }
}

/// Reads the operation a prompt names, as [`prompt_operation_id`] does, and
/// fingerprints the request.
///
/// # Errors
///
/// The message the client is told when the operation's name is malformed.
pub fn prompt_operation(
    version: ProtocolVersion,
    params: Option<&Value>,
    mode: &ModeId,
    permission_mode: PermissionMode,
) -> Result<Option<PromptOperation>, &'static str> {
    let Some(id) = prompt_operation_id(version, params)? else {
        return Ok(None);
    };
    let mut hasher = ContentHasher::new();
    hasher.update(b"trogonai.acp.prompt.v1\0");
    canonical_hash(params.unwrap_or(&Value::Null), &mut hasher);
    hasher.update(b"\0mode\0");
    hasher.update(mode.as_str().as_bytes());
    hasher.update(b"\0permission\0");
    hasher.update(format!("{permission_mode:?}").as_bytes());
    Ok(Some(PromptOperation {
        id,
        fingerprint: hasher.finish(),
    }))
}

fn canonical_hash(value: &Value, hasher: &mut ContentHasher) {
    match value {
        Value::Null => hasher.update(b"n"),
        Value::Bool(value) => hasher.update(if *value { b"t" } else { b"f" }),
        Value::Number(value) => {
            hasher.update(b"#");
            hasher.update(value.to_string().as_bytes());
            hasher.update(b";");
        }
        Value::String(value) => {
            hasher.update(b"s");
            hasher.update(value.len().to_string().as_bytes());
            hasher.update(b":");
            hasher.update(value.as_bytes());
        }
        Value::Array(values) => {
            hasher.update(b"[");
            for value in values {
                canonical_hash(value, hasher);
            }
            hasher.update(b"]");
        }
        Value::Object(values) => {
            hasher.update(b"{");
            let mut keys: Vec<_> = values.keys().collect();
            keys.sort_unstable();
            for key in keys {
                hasher.update(key.len().to_string().as_bytes());
                hasher.update(b":");
                hasher.update(key.as_bytes());
                canonical_hash(&values[key], hasher);
            }
            hasher.update(b"}");
        }
    }
}

#[cfg(test)]
mod tests;
