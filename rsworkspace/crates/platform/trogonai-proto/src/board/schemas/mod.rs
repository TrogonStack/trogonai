mod codec;

pub use crate::r#gen::trogonai::board::schemas::v1;

pub use codec::SchemaEventPayloadError;
pub use v1::__buffa::oneof::board_schema_event::Event as BoardSchemaEventCase;
pub use v1::__buffa::oneof::schema_event::Event as SchemaEventCase;
