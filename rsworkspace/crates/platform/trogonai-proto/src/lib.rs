#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
#[cfg(any(
    feature = "gateway",
    feature = "board",
    feature = "board-issues",
    feature = "tenants",
    feature = "schedules",
    feature = "decider",
    feature = "peers",
    feature = "teams",
    feature = "files",
    feature = "agent-vault",
    feature = "project-memberships",
    feature = "hierarchy-agent-placements",
    feature = "grpc-nats-micro",
    feature = "rex",
    feature = "policy",
    feature = "model-access",
    feature = "audit",
    feature = "sealing",
    feature = "secrets-exchange",
    feature = "evaluation"
))]
mod r#gen;

#[cfg(any(
    feature = "gateway",
    feature = "board",
    feature = "board-issues",
    feature = "tenants",
    feature = "schedules",
    feature = "peers",
    feature = "teams",
    feature = "files",
    feature = "agent-vault",
    feature = "project-memberships"
))]
mod codec;

pub mod constants;

#[cfg(feature = "session-contracts")]
#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "Buffa emits message and view modules that reference each other"
    )
)]
mod session_gen;

#[cfg(feature = "session-contracts")]
pub mod session_contracts;

#[cfg(feature = "chrono")]
pub mod convert;

#[cfg(feature = "gateway")]
pub mod gateway;

#[cfg(feature = "board")]
pub mod board;

#[cfg(feature = "board-issues")]
pub mod issues;
#[cfg(feature = "schedules")]
pub mod scheduler;
#[cfg(feature = "tenants")]
pub mod tenants;

#[cfg(feature = "decider")]
pub mod decider;

#[cfg(feature = "peers")]
pub mod peers;

#[cfg(feature = "teams")]
pub mod teams;

#[cfg(feature = "files")]
pub mod files;

#[cfg(feature = "agent-vault")]
pub mod agent_vault;

#[cfg(feature = "project-memberships")]
pub mod project_memberships;

/// Hierarchy-owned Agent placement contracts (ADR#0025, ADR#0066).
///
/// Re-exported under this name because `trogonai_proto::hierarchy` already
/// means `trogon.hierarchy` (`NodeId`).
#[cfg(feature = "hierarchy-agent-placements")]
pub mod hierarchy_agent_placements {
    pub use crate::r#gen::trogon::hierarchy::v1alpha1 as hierarchy_v1alpha1;
    pub use crate::r#gen::trogonai::agents::agents::v1alpha1 as agents_v1alpha1;
    pub use crate::r#gen::trogonai::hierarchy::agent_placements::state::v1alpha1 as state_v1alpha1;
    pub use crate::r#gen::trogonai::hierarchy::agent_placements::v1alpha1;
    pub use crate::r#gen::trogonai::projects::projects::v1alpha1 as projects_v1alpha1;

    pub use state_v1alpha1::__buffa::oneof::state::State as AgentPlacementStateCase;
    pub use v1alpha1::__buffa::oneof::agent_placement_event::Event as AgentPlacementEventCase;
}

#[cfg(feature = "schedules")]
pub use crate::r#gen::trogon::content;

#[cfg(feature = "grpc-nats-micro")]
pub use crate::r#gen::trogon::nats;

#[cfg(any(
    feature = "schedules",
    feature = "decider",
    feature = "grpc-nats-micro",
    feature = "rex",
    feature = "policy"
))]
pub mod google;

#[cfg(feature = "rex")]
pub use crate::r#gen::trogonai::rex;

#[cfg(any(feature = "policy", feature = "evaluation"))]
pub use crate::r#gen::trogonai::policy;

#[cfg(feature = "model-access")]
pub use crate::r#gen::trogonai::model_access;

#[cfg(any(feature = "audit", feature = "policy"))]
pub use crate::r#gen::trogonai::platform;

#[cfg(feature = "sealing")]
pub use crate::r#gen::trogonai::platform::sealing;

/// Descriptor set shared by Session lease issuers and holders for wire preflight.
#[cfg(feature = "sealing")]
pub const SESSION_LEASE_DESCRIPTOR: &[u8] = include_bytes!("session-lease-descriptor.json");

#[cfg(feature = "key-custody")]
pub use crate::r#gen::trogonai::platform::key_custody;

#[cfg(any(feature = "audit", feature = "credential-broker", feature = "evaluation"))]
pub use crate::r#gen::trogonai::session;

#[cfg(feature = "secrets-exchange")]
pub use crate::r#gen::trogonai::secrets;

#[cfg(feature = "evaluation")]
pub mod evaluation;

#[cfg(any(feature = "policy", feature = "model-access", feature = "files"))]
pub use crate::r#gen::trogonai::connections;

#[cfg(feature = "credential-broker")]
pub use crate::r#gen::trogonai::tools;

#[cfg(any(
    feature = "policy",
    feature = "model-access",
    feature = "files",
    feature = "project-memberships",
    feature = "hierarchy-agent-placements"
))]
pub use crate::r#gen::trogonai::projects;

#[cfg(any(
    feature = "policy",
    feature = "model-access",
    feature = "evaluation",
    feature = "hierarchy-agent-placements"
))]
pub use crate::r#gen::trogon::hierarchy;

#[cfg(any(
    feature = "policy",
    feature = "model-access",
    feature = "evaluation",
    feature = "hierarchy-agent-placements"
))]
pub use crate::r#gen::trogonai::agents;

#[cfg(feature = "grpc-nats-micro")]
pub use crate::r#gen::trogonai::grpc_nats_micro;

/// Failure decoding a registered event payload to canonical JSON.
#[cfg(feature = "schedules")]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventDecodeError {
    #[error("failed to decode '{type_url}' payload as json: {message}")]
    Json { type_url: String, message: String },
}

/// Decodes a wire-format event payload into its canonical JSON text, keyed by
/// the event's protobuf type (full name or `type.googleapis.com/` URL).
///
/// Protobuf wire encoding is not canonical, so two semantically identical
/// messages can serialize to different bytes. Comparing the decoded JSON sidesteps
/// that, which lets conformance tooling assert event equality by meaning rather
/// than by raw bytes.
///
/// Returns `Ok(None)` only for unregistered types; a registered type whose payload
/// fails to decode returns `Err`, so malformed output of a known event is never
/// mistaken for an unknown type.
#[cfg(feature = "schedules")]
pub fn decode_event_to_json(type_url: &str, payload: &[u8]) -> Result<Option<String>, EventDecodeError> {
    static REGISTRY: std::sync::OnceLock<buffa::type_registry::TypeRegistry> = std::sync::OnceLock::new();

    let registry = REGISTRY.get_or_init(|| {
        let mut registry = buffa::type_registry::TypeRegistry::new();
        #[cfg(feature = "schedules")]
        r#gen::trogonai::scheduler::schedules::v1::register_types(&mut registry);
        registry
    });

    let normalized = if type_url.starts_with("type.googleapis.com/") {
        std::borrow::Cow::Borrowed(type_url)
    } else {
        std::borrow::Cow::Owned(format!("type.googleapis.com/{type_url}"))
    };

    let Some(entry) = registry.json_any_by_url(&normalized) else {
        return Ok(None);
    };
    (entry.to_json)(payload)
        .map(|value| Some(value.to_string()))
        .map_err(|message| EventDecodeError::Json {
            type_url: normalized.into_owned(),
            message,
        })
}

#[cfg(all(test, feature = "schedules"))]
mod tests;

#[cfg(all(
    test,
    any(
        feature = "schedules",
        feature = "decider",
        feature = "grpc-nats-micro",
        feature = "policy",
        feature = "model-access",
        feature = "audit",
        feature = "secrets-exchange",
        feature = "evaluation"
    )
))]
mod codec_conformance_tests;
