use serde::Deserialize;

use crate::SnapshotState;

#[derive(Debug, Deserialize)]
pub(crate) struct SnapshotWire {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) status: SnapshotState,
    pub(crate) origin: String,
    pub(crate) platform: bool,
    pub(crate) anonymous: bool,
    pub(crate) bytes: Option<u64>,
    pub(crate) error: Option<String>,
}
