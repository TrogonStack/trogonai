use serde::{Deserialize, Serialize};

/// How the proxy carried an allowed egress connection.
///
/// `Spliced` relays the bytes without reading them, `Terminated` ends the client's TLS at the proxy and reads each
/// request, and `Plain` reads each request of a plain-HTTP connection.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressCarriage {
    Spliced,
    Terminated,
    Plain,
}
