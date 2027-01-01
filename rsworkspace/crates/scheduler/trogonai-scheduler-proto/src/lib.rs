#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Scheduler protobuf types with their event and snapshot codecs.

mod codec;
mod constants;
#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;

pub use r#gen::trogonai::scheduler::schedules::checkpoints::v1 as checkpoints_v1;
pub use r#gen::trogonai::scheduler::schedules::projections::v1 as projections_v1;
pub use r#gen::trogonai::scheduler::schedules::queries::v1 as queries_v1;
pub use r#gen::trogonai::scheduler::schedules::state::v1 as state_v1;
pub use r#gen::trogonai::scheduler::schedules::v1;

pub use codec::{ScheduleEventPayloadError, StateSnapshotPayloadError};
pub use constants::{
    CREATE_SCHEDULE_TYPE_URL, PAUSE_SCHEDULE_TYPE_URL, REMOVE_SCHEDULE_TYPE_URL, RESUME_SCHEDULE_TYPE_URL,
    SCHEDULES_STATE_SCHEMA_VERSION,
};
pub use v1::__buffa::oneof::delivery::Kind as DeliveryKind;
pub use v1::__buffa::oneof::delivery::nats_message::source::Kind as SourceKind;
pub use v1::__buffa::oneof::schedule::Kind as ScheduleKind;
pub use v1::__buffa::oneof::schedule_event::Event as ScheduleEventCase;
pub use v1::__buffa::oneof::schedule_status::Kind as ScheduleStatusKind;

/// Failure decoding a registered event payload to canonical JSON.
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
pub fn decode_event_to_json(type_url: &str, payload: &[u8]) -> Result<Option<String>, EventDecodeError> {
    static REGISTRY: std::sync::OnceLock<buffa::type_registry::TypeRegistry> = std::sync::OnceLock::new();

    let registry = REGISTRY.get_or_init(|| {
        let mut registry = buffa::type_registry::TypeRegistry::new();
        v1::register_types(&mut registry);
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

#[cfg(test)]
mod codec_conformance_tests;
#[cfg(test)]
mod tests;
