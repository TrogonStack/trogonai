use anyhow::Result;
use board_domain::board::Principal;
use sha2::{Digest, Sha256};

use crate::caller::{AccessError, Caller};

pub(crate) fn root_id(caller: &Caller, external_thread: &str) -> Result<String> {
    let Principal::Workload(workload) = &caller.access.principal else {
        return Err(AccessError::Denied.into());
    };
    let digest = Sha256::digest(serde_json::to_vec(&("slack", workload.as_str(), external_thread))?);
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    Ok(format!(
        "thr-{}",
        ulid::Ulid::from_bytes(bytes).to_string().to_ascii_lowercase()
    ))
}
