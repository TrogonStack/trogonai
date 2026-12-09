use serde::{Deserialize, Serialize};

use crate::CallLimit;

/// What a matching [`RequestRule`](crate::RequestRule) does with the request.
///
/// `AllowUpTo` allows the request while the rule's [`CallLimit`] has room in the current window, and refuses it once
/// the window's requests are spent.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestRuleAction {
    Allow,
    Deny,
    AllowUpTo(CallLimit),
}
