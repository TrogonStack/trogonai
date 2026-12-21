use crate::principal_id::PrincipalId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Principal {
    Person(PrincipalId),
    Workload(PrincipalId),
}
