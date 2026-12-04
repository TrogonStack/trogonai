use serde::{Deserialize, Serialize};

use crate::ConnectorSourceBinding;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ConnectorSourceChange {
    Bind(ConnectorSourceBinding),
    Unbind(ConnectorSourceBinding),
}

impl ConnectorSourceChange {
    pub fn binding(&self) -> &ConnectorSourceBinding {
        match self {
            Self::Bind(binding) | Self::Unbind(binding) => binding,
        }
    }
}
