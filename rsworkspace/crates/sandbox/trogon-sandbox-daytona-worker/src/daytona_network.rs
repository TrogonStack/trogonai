use serde::Serialize;

/// Outbound rules for a v2 sandbox.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize)]
pub struct DaytonaNetwork {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_all: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow_cidrs: Vec<String>,
}

impl DaytonaNetwork {
    pub(crate) fn is_empty(&self) -> bool {
        self.block_all.is_none() && self.allow_cidrs.is_empty()
    }
}
