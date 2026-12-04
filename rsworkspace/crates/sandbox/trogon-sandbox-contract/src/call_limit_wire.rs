use serde::{Deserialize, Serialize};

/// A [`CallLimit`](crate::CallLimit) as it crosses the wire, before it is checked.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CallLimitWire {
    pub(crate) maximum: u32,
    pub(crate) window_seconds: u32,
}
