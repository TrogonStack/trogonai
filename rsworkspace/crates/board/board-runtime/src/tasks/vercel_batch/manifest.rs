use anyhow::Result;
use buffa::Message;
use trogonai_board_threads_proto::threads::v1::TaskBatchManifest;

pub(super) fn decode_manifest(bytes: &[u8]) -> Result<TaskBatchManifest> {
    Ok(TaskBatchManifest::decode_from_slice(bytes)?)
}
