use anyhow::Result;
use buffa::Message;
use trogonai_proto::board::threads::v1::TaskBatchManifest;

use super::{VercelBatchReceipt, constants::CREATED};

pub(super) fn decode_manifest(kind: &str, bytes: &[u8]) -> Result<TaskBatchManifest> {
    if kind == CREATED && bytes.first() == Some(&b'{') {
        let receipt: VercelBatchReceipt = serde_json::from_slice(bytes)?;
        return Ok(TaskBatchManifest {
            chunk_count: None,
            plan_digest: None,
            items: Vec::new(),
            quarantined_item_indexes: Vec::new(),
            channel: receipt.channel.as_str().to_owned(),
            request: receipt.request,
            thread_ids: receipt.threads,
            reservation_attempt_id: None,
        });
    }
    Ok(TaskBatchManifest::decode_from_slice(bytes)?)
}
