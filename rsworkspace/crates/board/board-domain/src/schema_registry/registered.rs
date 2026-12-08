use serde_json::Value;

use crate::board::Principal;
use crate::thread::ActorProfile;

/// One registered version of a board data schema and who registered it.
#[derive(Clone, Debug, PartialEq)]
pub struct RegisteredBoardSchema {
    pub name: String,
    pub version: u32,
    pub description: Option<String>,
    pub schema: Value,
    pub actor: String,
    pub principal: Option<Principal>,
    pub profile: Option<ActorProfile>,
    pub at_ms: u64,
}
