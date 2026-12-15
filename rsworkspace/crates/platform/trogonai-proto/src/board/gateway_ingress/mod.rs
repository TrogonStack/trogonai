mod codec;

pub use crate::r#gen::trogonai::board::gateway_ingress::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::gateway_ingress::v1;

pub use codec::{
    GatewayBindingEventPayloadError, GatewayBindingStateSnapshotPayloadError, GatewayIngressEventPayloadError,
    GatewayIngressStateSnapshotPayloadError, gateway_binding_event_kind, gateway_ingress_event_kind,
};
pub use v1::__buffa::oneof::gateway_binding_event::Event as GatewayBindingEventCase;
pub use v1::__buffa::oneof::gateway_ingress_event::Event as GatewayIngressEventCase;
