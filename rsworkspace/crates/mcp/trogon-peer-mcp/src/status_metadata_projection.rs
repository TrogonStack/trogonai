use serde::Serialize;
use trogonai_proto::peers::v1alpha1::{MessageStatus, PrivateWorkStatus};

use crate::message_metadata_projection::MessageMetadataProjection;

/// Safe model-facing peer_status output. Accepted receipts keep message identity
/// and may include verified private work progress; queued role receipts expose
/// only status, deadline, and observation time.
#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum StatusMetadataProjection {
    Accepted {
        #[serde(flatten)]
        message: MessageMetadataProjection,
        status: MessageStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        work_status: Option<PrivateWorkStatus>,
        observed_at: String,
    },
    Queued {
        status: MessageStatus,
        queued_until_ms: u64,
        observed_at: String,
    },
}
