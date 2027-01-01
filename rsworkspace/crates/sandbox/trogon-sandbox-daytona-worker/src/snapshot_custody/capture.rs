use serde::{Deserialize, Serialize};

/// A missing image is authoritative only after the worker has observed it in the retained project.
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Capture {
    Intent,
    Accepted { id: String },
    Observed { id: String },
    Kept { id: String },
    Deleted { id: String },
}

impl Capture {
    pub(super) fn id(&self) -> Option<&str> {
        match self {
            Self::Intent => None,
            Self::Accepted { id } | Self::Observed { id } | Self::Kept { id } | Self::Deleted { id } => Some(id),
        }
    }
}
