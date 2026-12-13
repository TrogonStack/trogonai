use super::{capture_error::CaptureError, capture_id::CaptureId};

#[derive(serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SnapshotCommandInput {
    Snapshot { id: String, guest_synced: bool },
}

impl SnapshotCommandInput {
    pub(crate) fn id(&self) -> &str {
        let Self::Snapshot { id, .. } = self;
        id
    }
}

pub(crate) struct CaptureRequest {
    pub(crate) id: CaptureId,
}

impl TryFrom<SnapshotCommandInput> for CaptureRequest {
    type Error = CaptureError;

    fn try_from(input: SnapshotCommandInput) -> Result<Self, Self::Error> {
        let SnapshotCommandInput::Snapshot { id, guest_synced } = input;
        let id = CaptureId::try_from(id)?;
        if !guest_synced {
            return Err(CaptureError::GuestNotSynced);
        }
        Ok(Self { id })
    }
}
