use std::net::IpAddr;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{EgressAllowance, EgressCarriage, EgressCredential, LeaseId, RecordedRequest, SecretName};

/// Structured record of one connection or one request a lease's egress proxy let through.
///
/// A record with no `request` is a connection; one with a `request` is a request on a connection the proxy read,
/// sent upstream after every check passed. `host` is the sniffed SNI or proxy target and is absent when none was
/// available, and `dest_ip` is the address dialed, absent when the proxy did not resolve the name itself.
/// `allowed_by` is the rule, range or verdict that let the connection through. `bindings` names each secret binding
/// whose sentinel was swapped for its real value in the request, and `credential` the credential a domain rule added
/// to it; neither ever carries a value. `dropped_before` counts the records the publisher's rate limit dropped since
/// the one it published before this, so a gap in the stream shows. `at` uses serde's `SystemTime` encoding of `secs_since_epoch` and
/// `nanos_since_epoch`.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct EgressRecord {
    pub lease_id: LeaseId,
    pub host: Option<String>,
    pub port: u16,
    pub dest_ip: Option<IpAddr>,
    pub allowed_by: EgressAllowance,
    pub carried: EgressCarriage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RecordedRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<SecretName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<EgressCredential>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dropped_before: u64,
    pub at: SystemTime,
}

pub(crate) fn is_zero(count: &u64) -> bool {
    *count == 0
}

impl EgressRecord {
    /// Whether the request sent a credential upstream: a substituted binding or one a domain rule added.
    pub fn carried_credential(&self) -> bool {
        !self.bindings.is_empty() || self.credential.is_some()
    }
}
