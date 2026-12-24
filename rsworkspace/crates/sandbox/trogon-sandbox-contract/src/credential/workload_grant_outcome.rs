use serde::{Deserialize, Serialize};

use crate::{CredentialError, WorkloadGrantResponse};

/// The credential broker's reply to a [`WorkloadGrantRequest`](crate::WorkloadGrantRequest), tagged by `outcome`.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum WorkloadGrantOutcome {
    Ok(WorkloadGrantResponse),
    Err(CredentialError),
}
