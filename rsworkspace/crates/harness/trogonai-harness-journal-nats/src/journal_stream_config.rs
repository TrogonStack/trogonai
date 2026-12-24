use async_nats::jetstream::stream::{self, StorageType};

use crate::{JournalStreamName, JournalSubjectPrefix};

/// The stream and subject prefix one incarnation of the journals lives in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalStreamConfig {
    stream: JournalStreamName,
    subject_prefix: JournalSubjectPrefix,
}

impl JournalStreamConfig {
    /// Names an incarnation.
    #[must_use]
    pub fn new(stream: JournalStreamName, subject_prefix: JournalSubjectPrefix) -> Self {
        Self { stream, subject_prefix }
    }

    /// The stream holding this incarnation.
    #[must_use]
    pub fn stream(&self) -> &JournalStreamName {
        &self.stream
    }

    /// The subject prefix every journal subject starts with.
    #[must_use]
    pub fn subject_prefix(&self) -> &JournalSubjectPrefix {
        &self.subject_prefix
    }

    /// The subjects the stream must bind.
    #[must_use]
    pub fn stream_subjects(&self) -> String {
        format!("{}.>", self.subject_prefix)
    }

    /// A stream configuration this store can run on, with `replicas` copies.
    ///
    /// Message gets go to the stream leader, so the head is never read from a
    /// lagging follower. Single-message deletes are denied; checkpoints still
    /// purge the tail they replace.
    #[must_use]
    pub fn stream_config(&self, replicas: usize) -> stream::Config {
        stream::Config {
            name: self.stream.as_str().to_owned(),
            subjects: vec![self.stream_subjects()],
            storage: StorageType::File,
            num_replicas: replicas,
            allow_direct: false,
            deny_delete: true,
            ..Default::default()
        }
    }
}
