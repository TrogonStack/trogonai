use serde::Serialize;
use trogonai_proto::peers::v1alpha1::MessageStatus;

use crate::message_metadata_projection::MessageMetadataProjection;

/// Safe model-facing peer_status output. Accepted receipts keep message identity;
/// queued role receipts expose only status, deadline, and observation time.
#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum StatusMetadataProjection {
    Accepted {
        #[serde(flatten)]
        message: MessageMetadataProjection,
        status: MessageStatus,
        observed_at: String,
    },
    Queued {
        status: MessageStatus,
        queued_until_ms: u64,
        observed_at: String,
    },
}
