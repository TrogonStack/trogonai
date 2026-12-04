use super::WorkspaceRoot;
use serde::{Deserialize, Serialize};
pub fn serialize<S: serde::Serializer>(value: &Option<WorkspaceRoot>, serializer: S) -> Result<S::Ok, S::Error> {
    value.as_ref().map(WorkspaceRoot::as_str).serialize(serializer)
}
pub fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<WorkspaceRoot>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|s| WorkspaceRoot::new(&s).ok_or_else(|| serde::de::Error::custom("invalid workspace root")))
        .transpose()
}
