mod codec;
mod legacy_json;

pub use crate::r#gen::trogonai::board::tenants::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::tenants::v1;

pub use codec::{
    TenantDefinitionsEventPayloadError, TenantDefinitionsStateSnapshotPayloadError, tenant_definition_event_kind,
};
pub use v1::__buffa::oneof::tenant_definitions_event::Event as TenantDefinitionsEventCase;
