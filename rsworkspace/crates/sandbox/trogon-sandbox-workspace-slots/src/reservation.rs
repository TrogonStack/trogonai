use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{BranchName, Commit, ReservationId};

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct Reservation {
    pub id: ReservationId,
    pub path: PathBuf,
    pub commit: Commit,
    pub branch: BranchName,
    /// The exact host object directory the worker must bind read-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_objects: Option<PathBuf>,
}
