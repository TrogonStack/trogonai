use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::egress_record::is_zero;

use crate::SecretName;

/// What one lease did with one destination, as its egress proxy saw it.
///
/// `host` is the name the lease used, or the address when it used none. `bindings` names at most
/// [`MAX_ACTIVITY_BINDINGS`](crate::MAX_ACTIVITY_BINDINGS) secret bindings substituted into requests to it, never
/// their values. `connections` counts tunnels let through; plain HTTP is admitted request by request and adds only
/// to `requests`. `bytes_sent` counts what went upstream on connections that finished.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct DestinationActivity {
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub connections: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub requests: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub denied: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub bytes_sent: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<SecretName>,
    pub last_at: SystemTime,
}
