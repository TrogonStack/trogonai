use buffa::MessageName as _;
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

/// The event type persisted for every registration stream event.
pub const KEY_BACKEND_EVENT_TYPE: &str = pb::KeyBackendEvent::FULL_NAME;
