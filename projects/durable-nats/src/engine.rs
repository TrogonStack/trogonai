//! Instance-scoped discovery for engine capabilities.
//!
//! Discovery is intentionally stateless: the NATS and Connect transports
//! return the same contract without loading or creating an origin's state.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::protocol::{RequestHead, VERSION};

pub const ENGINE_INFO_KIND: &str = "engine.info";
pub const ENGINE_INFO_CAPABILITY: &str = "engine.info.v1";
pub const PROMISE_SETTLEMENT_SEQUENCE_CAPABILITY: &str = "promise.settlement_sequence.v1";
pub const TASK_ATTEMPT_CAPABILITY: &str = "task.attempt.v1";
pub const TASK_RETRY_ACCOUNTING_CAPABILITY: &str = "task.retry_accounting.v1";
pub const TASK_VERSION_ADMISSION_CAPABILITY: &str = "task.version_admission.v1";
pub const TASK_VERSION_ROUTING_CAPABILITY: &str = "task.version_routing.v1";
pub const SIGNAL_INBOX_CAPABILITY: &str = "signal.inbox.v1";
pub const OBJECT_INVOKE_CAPABILITY: &str = "object.invoke.v1";
pub const ACTOR_COORDINATION_CAPABILITY: &str = "object.coordination.v1";
pub const OBJECT_TURN_FIFO_CAPABILITY: &str = "object.turn.fifo.v1";
pub const OBJECT_TURN_CAPABILITY: &str = "object.turn.v1";
pub const OBJECT_STATE_CAPABILITY: &str = "object.state.v1";
pub const RUN_CANCELLATION_CAPABILITY: &str = "run.cancellation.v1";
pub const RUN_COMPENSATION_CAPABILITY: &str = "run.compensation.v1";
pub const RUN_ARCHIVE_CAPABILITY: &str = "run.archive.v1";
pub const ENGINE_CAPABILITIES: &[&str] = &[
    ENGINE_INFO_CAPABILITY,
    PROMISE_SETTLEMENT_SEQUENCE_CAPABILITY,
    TASK_ATTEMPT_CAPABILITY,
    TASK_RETRY_ACCOUNTING_CAPABILITY,
    TASK_VERSION_ADMISSION_CAPABILITY,
    TASK_VERSION_ROUTING_CAPABILITY,
    SIGNAL_INBOX_CAPABILITY,
    OBJECT_STATE_CAPABILITY,
    OBJECT_TURN_CAPABILITY,
    OBJECT_TURN_FIFO_CAPABILITY,
    OBJECT_INVOKE_CAPABILITY,
    ACTOR_COORDINATION_CAPABILITY,
    RUN_CANCELLATION_CAPABILITY,
    RUN_COMPENSATION_CAPABILITY,
    RUN_ARCHIVE_CAPABILITY,
];
pub const ENGINE_INFO_SCOPE: &str = "responding_instance";

static INSTANCE_ID: OnceLock<String> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineInfo {
    #[serde(rename = "protocolVersion")]
    pub protocol_version: String,
    #[serde(rename = "engineVersion")]
    pub engine_version: String,
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    pub capabilities: Vec<String>,
    pub scope: String,
}

impl EngineInfo {
    pub fn current() -> Self {
        Self {
            protocol_version: VERSION.to_owned(),
            engine_version: env!("CARGO_PKG_VERSION").to_owned(),
            instance_id: instance_id().to_owned(),
            capabilities: ENGINE_CAPABILITIES
                .iter()
                .map(|capability| (*capability).to_owned())
                .collect(),
            scope: ENGINE_INFO_SCOPE.to_owned(),
        }
    }
}

pub fn instance_id() -> &'static str {
    INSTANCE_ID
        .get_or_init(|| format!("engine-{}", crate::protocol::new_corr_id()))
        .as_str()
}

pub fn info_response(head: &RequestHead) -> Vec<u8> {
    crate::protocol::response(ENGINE_INFO_KIND, &head.corr_id, 200, EngineInfo::current())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_advertises_only_the_tested_instance_contract() {
        let info = EngineInfo::current();
        assert_eq!(info.protocol_version, VERSION);
        assert_eq!(
            info.capabilities,
            ENGINE_CAPABILITIES
                .iter()
                .map(|capability| (*capability).to_owned())
                .collect::<Vec<_>>()
        );
        assert_eq!(info.scope, ENGINE_INFO_SCOPE);
        assert!(info.instance_id.starts_with("engine-"));
    }
}
