use async_nats::jetstream::stream::Info;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ProjectionRevision {
    created_ns: i128,
    first_sequence: u64,
    last_sequence: u64,
    messages: u64,
}

impl From<&Info> for ProjectionRevision {
    fn from(info: &Info) -> Self {
        Self {
            created_ns: info.created.unix_timestamp_nanos(),
            first_sequence: info.state.first_sequence,
            last_sequence: info.state.last_sequence,
            messages: info.state.messages,
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ProjectionCursor {
    pub(crate) revision: ProjectionRevision,
    pub(crate) last_key: String,
}
