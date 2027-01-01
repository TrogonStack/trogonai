use serde::Deserialize;

use crate::snapshot_wire::SnapshotWire;
use crate::{SnapshotRecordError, SnapshotState};

/// A Daytona v2 image that can back a native filesystem snapshot.
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "SnapshotWire")]
pub struct SnapshotRecord {
    pub id: String,
    pub name: String,
    pub state: SnapshotState,
    pub size: Option<u64>,
    pub error_reason: Option<String>,
    capture: bool,
}

impl SnapshotRecord {
    pub(crate) fn is_capture(&self) -> bool {
        self.capture
    }
}

impl TryFrom<SnapshotWire> for SnapshotRecord {
    type Error = SnapshotRecordError;

    fn try_from(wire: SnapshotWire) -> Result<Self, Self::Error> {
        if wire.id.is_empty() {
            return Err(SnapshotRecordError::MissingId);
        }
        if wire.name.is_empty() {
            return Err(SnapshotRecordError::MissingName);
        }
        Ok(Self {
            id: wire.id,
            name: wire.name,
            state: wire.status,
            capture: wire.origin == "capture" && !wire.platform && !wire.anonymous,
            size: wire.bytes,
            error_reason: wire.error,
        })
    }
}

#[cfg(test)]
mod tests;
