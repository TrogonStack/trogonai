use serde::{Deserialize, Serialize};

/// One direction of smart HTTP Git access.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitCredentialOperation {
    Fetch,
    Push,
}
