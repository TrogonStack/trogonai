//! Instance-scoped engine discovery.
//!
//! The response describes only the engine process that answered the request.
//! It does not establish a deployment-wide capability contract.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::error::{ClientError, Result};
use crate::network::Transport;

pub const ENGINE_INFO_KIND: &str = "engine.info";
pub const ENGINE_INFO_CAPABILITY: &str = "engine.info.v1";
pub const ENGINE_INFO_SCOPE: &str = "responding_instance";

/// Capability required before a workflow may race branches or use a timed
/// wait. It guarantees that every settled promise carries the origin's
/// settlement sequence, assigned in the settling write.
pub const SETTLEMENT_SEQUENCE_CAPABILITY: &str = "promise.settlement_sequence.v1";

/// Capability required before the application retry budget can be retained
/// run-wide on the engine task record.
pub const TASK_RETRY_ACCOUNTING_CAPABILITY: &str = "task.retry_accounting.v1";

/// Capabilities required by the supported Rust client for normal operation.
pub const RUST_CLIENT_REQUIRED_CAPABILITIES: &[&str] = &[];
/// Capabilities the Rust client can use when they are available.
pub const RUST_CLIENT_OPTIONAL_CAPABILITIES: &[&str] = &[ENGINE_INFO_CAPABILITY];
/// Capabilities required by the supported Rust worker for normal operation.
pub const RUST_WORKER_REQUIRED_CAPABILITIES: &[&str] = &[];
/// Capabilities the Rust worker can use when they are available.
pub const RUST_WORKER_OPTIONAL_CAPABILITIES: &[&str] = &[ENGINE_INFO_CAPABILITY];

/// Discovery metadata reported by one engine instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineInfo {
    pub protocol_version: String,
    pub engine_version: String,
    pub instance_id: String,
    #[serde(default)]
    pub capabilities: BTreeSet<String>,
    pub scope: String,
}

impl EngineInfo {
    pub fn supports(&self, capability: &str) -> bool {
        self.capabilities.contains(capability)
    }

    pub fn is_responding_instance(&self) -> bool {
        self.scope == ENGINE_INFO_SCOPE
    }

    pub fn missing_capabilities<'a>(
        &self,
        capabilities: impl IntoIterator<Item = &'a str>,
    ) -> BTreeSet<String> {
        capabilities
            .into_iter()
            .filter(|capability| !self.supports(capability))
            .map(str::to_owned)
            .collect()
    }
}

/// Require one capability on the responding engine, or fail with the typed
/// compatibility error before the caller writes anything.
pub(crate) fn require_capability(info: &EngineInfo, capability: &str) -> Result<()> {
    if info.supports(capability) {
        return Ok(());
    }
    Err(ClientError::EngineIncompatible {
        message: format!("engine does not support required capability {capability}"),
        status: None,
        missing_capabilities: BTreeSet::from([capability.to_owned()]),
        engine_info: Some(Box::new(info.clone())),
    })
}

/// Capability requirements for worker admission.
///
/// Empty requirements preserve the historical startup path: no discovery
/// request is made. Configured requirements are checked before the worker
/// connects or subscribes to its delivery subject.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineRequirements {
    required: BTreeSet<String>,
    optional: BTreeSet<String>,
}

impl EngineRequirements {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn required<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.required = capabilities.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_required<I, S>(self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.required(capabilities)
    }

    pub fn optional<I, S>(mut self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.optional = capabilities.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_optional<I, S>(self, capabilities: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.optional(capabilities)
    }

    pub fn required_capabilities(&self) -> &BTreeSet<String> {
        &self.required
    }

    pub fn optional_capabilities(&self) -> &BTreeSet<String> {
        &self.optional
    }

    pub fn is_empty(&self) -> bool {
        self.required.is_empty() && self.optional.is_empty()
    }

    pub fn has_required(&self) -> bool {
        !self.required.is_empty()
    }

    pub fn missing_required(&self, info: &EngineInfo) -> BTreeSet<String> {
        self.required
            .iter()
            .filter(|capability| !info.supports(capability))
            .cloned()
            .collect()
    }

    pub fn missing_optional(&self, info: &EngineInfo) -> BTreeSet<String> {
        self.optional
            .iter()
            .filter(|capability| !info.supports(capability))
            .cloned()
            .collect()
    }
}

/// Read the capability contract of the engine instance that answers.
///
/// A legacy engine that rejects `engine.info` as an unknown operation is
/// incompatible. Transient statuses and transport failures are unavailable so
/// the caller can retry. Authentication and authorization statuses are
/// returned unchanged.
pub async fn discover_engine(transport: &Transport) -> Result<EngineInfo> {
    let response = match transport
        .send(ENGINE_INFO_KIND, serde_json::json!({}))
        .await
    {
        Ok(response) => response,
        Err(ClientError::ServerError { code, message }) => {
            return Err(discovery_status_error(code, message));
        }
        Err(ClientError::MalformedReply(error)) => {
            return Err(incompatible(
                format!("engine returned a malformed discovery reply: {error}"),
                None,
                None,
            ));
        }
        Err(error) => return Err(unavailable(error)),
    };

    if response.kind != ENGINE_INFO_KIND {
        return Err(incompatible(
            format!(
                "engine returned discovery kind {:?} instead of {ENGINE_INFO_KIND:?}",
                response.kind
            ),
            Some(response.head.status),
            None,
        ));
    }
    if !(200..300).contains(&response.head.status) {
        let message = response
            .data
            .as_str()
            .unwrap_or("discovery request failed")
            .to_owned();
        return Err(discovery_status_error(response.head.status, message));
    }

    let info: EngineInfo = serde_json::from_value(response.data).map_err(|error| {
        incompatible(
            format!("engine returned invalid discovery data: {error}"),
            None,
            None,
        )
    })?;
    if !info.is_responding_instance() {
        return Err(incompatible(
            format!(
                "engine returned unsupported discovery scope {:?}",
                info.scope
            ),
            None,
            Some(info),
        ));
    }
    Ok(info)
}

/// Alias for [`discover_engine`].
pub async fn discover(transport: &Transport) -> Result<EngineInfo> {
    discover_engine(transport).await
}

fn discovery_status_error(status: i32, message: String) -> ClientError {
    match status {
        400 | 404 | 501 => incompatible(
            format!("engine does not support {ENGINE_INFO_KIND}: status={status}"),
            Some(status),
            None,
        ),
        0 | 408 | 429 | 500..=599 => ClientError::EngineUnavailable {
            message: format!("engine discovery failed: status={status}"),
            status: Some(status),
            cause: Some(Box::new(ClientError::ServerError {
                code: status,
                message,
            })),
        },
        _ => ClientError::ServerError {
            code: status,
            message,
        },
    }
}

fn unavailable(error: ClientError) -> ClientError {
    if error.is_infrastructure() {
        let status = match &error {
            ClientError::ServerError { code, .. } => Some(*code),
            _ => None,
        };
        return ClientError::EngineUnavailable {
            message: format!("engine discovery unavailable: {error}"),
            status,
            cause: Some(Box::new(error)),
        };
    }
    error
}

fn incompatible(
    message: String,
    status: Option<i32>,
    engine_info: Option<EngineInfo>,
) -> ClientError {
    ClientError::EngineIncompatible {
        message,
        status,
        missing_capabilities: BTreeSet::new(),
        engine_info: engine_info.map(Box::new),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_sets_keep_discovery_optional_for_normal_operation() {
        assert!(RUST_CLIENT_REQUIRED_CAPABILITIES.is_empty());
        assert!(RUST_WORKER_REQUIRED_CAPABILITIES.is_empty());
        assert_eq!(RUST_CLIENT_OPTIONAL_CAPABILITIES, &[ENGINE_INFO_CAPABILITY]);
        assert_eq!(RUST_WORKER_OPTIONAL_CAPABILITIES, &[ENGINE_INFO_CAPABILITY]);
    }

    #[test]
    fn requirements_distinguish_required_and_optional_misses() {
        let info = EngineInfo {
            protocol_version: "2026-04-01".to_owned(),
            engine_version: "0.1.0".to_owned(),
            instance_id: "engine-test".to_owned(),
            capabilities: BTreeSet::from([ENGINE_INFO_CAPABILITY.to_owned()]),
            scope: ENGINE_INFO_SCOPE.to_owned(),
        };
        let requirements = EngineRequirements::new()
            .required([ENGINE_INFO_CAPABILITY])
            .optional(["engine.recovery.v1"]);

        assert!(requirements.missing_required(&info).is_empty());
        assert_eq!(
            requirements.missing_optional(&info),
            BTreeSet::from(["engine.recovery.v1".to_owned()])
        );
    }
}
