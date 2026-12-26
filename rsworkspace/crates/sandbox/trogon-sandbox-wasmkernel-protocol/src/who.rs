use serde::{Deserialize, Serialize};

/// The guest account a request runs as. wasmkernel offers these two and no others.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Who {
    User,
    Root,
}
