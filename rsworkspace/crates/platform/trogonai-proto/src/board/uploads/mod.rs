mod codec;

pub use crate::r#gen::trogonai::board::uploads::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::uploads::v1;

pub use codec::{UploadEventPayloadError, UploadStateSnapshotPayloadError, upload_event_kind};
pub use v1::__buffa::oneof::upload_event::Event as UploadEventCase;
