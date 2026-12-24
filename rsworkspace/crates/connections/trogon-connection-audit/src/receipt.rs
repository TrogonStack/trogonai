use crate::key::AuditFactKey;

/// The durable acknowledgement of one stored audit fact.
#[derive(Clone, Debug, PartialEq)]
pub struct AuditAck {
    event_id: String,
    stream: String,
    sequence: u64,
    duplicate: bool,
    key: AuditFactKey,
}

impl AuditAck {
    /// Rebuilds an acknowledgement from a durable stream position. Readers
    /// use this after independently verifying the stored fact.
    pub const fn from_parts(
        event_id: String,
        stream: String,
        sequence: u64,
        duplicate: bool,
        key: AuditFactKey,
    ) -> Self {
        Self {
            event_id,
            stream,
            sequence,
            duplicate,
            key,
        }
    }

    pub fn event_id(&self) -> &str {
        &self.event_id
    }

    pub fn stream(&self) -> &str {
        &self.stream
    }

    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    pub const fn duplicate(&self) -> bool {
        self.duplicate
    }

    pub const fn key(&self) -> &AuditFactKey {
        &self.key
    }
}
