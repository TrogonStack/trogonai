use anyhow::Result;
use board_domain::board::Principal;
use sha2::{Digest, Sha256};

use crate::caller::{AccessError, Caller};

pub(crate) fn root_id(board: &str, caller: &Caller, external_thread: &str) -> Result<String> {
    let Principal::Workload(workload) = &caller.access.principal else {
        return Err(AccessError::Denied.into());
    };
    let digest = Sha256::digest(serde_json::to_vec(&("slack", workload.as_str(), external_thread))?);
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    Ok(format!(
        "thr{}{}",
        crate::replay_id_separator(board),
        ulid::Ulid::from_bytes(bytes).to_string().to_ascii_lowercase()
    ))
}

/// Names the native reply an origin-bearing import creates when the connector sent no receipt id.
///
/// The id follows from the external message the reply copies, so every attempt at one logical
/// import claims its connector locations and message id as the same owner. A retry after an attempt
/// that reserved them but never appended therefore finishes the import instead of being refused.
pub(crate) fn imported_reply_id(
    board: &str,
    caller: &Caller,
    root: &str,
    external_thread: &str,
    external_message: &str,
) -> Result<String> {
    let Principal::Workload(workload) = &caller.access.principal else {
        return Err(AccessError::Denied.into());
    };
    let digest = Sha256::digest(serde_json::to_vec(&(
        "connector-reply",
        workload.as_str(),
        root,
        external_thread,
        external_message,
    ))?);
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    Ok(format!(
        "msg{}{}",
        crate::replay_id_separator(board),
        ulid::Ulid::from_bytes(bytes).to_string().to_ascii_lowercase()
    ))
}
