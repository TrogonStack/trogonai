use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionDefinition {
    pub id: String,
    pub name: String,
    pub description: String,
    pub color: String,
    pub retired: bool,
}
