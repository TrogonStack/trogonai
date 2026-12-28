use std::num::NonZeroU32;

use async_nats::jetstream::{kv, stream};
use trogon_decider_nats::SubjectScope;

use super::ControlError;
use super::subjects::ControlSubjects;

/// Tenant-isolated, byte-bounded control event stream and unused snapshot bucket.
#[derive(Debug, Clone)]
pub(crate) struct ControlStoreConfig {
    pub(crate) subjects: ControlSubjects,
    tenant: String,
    max_bytes: NonZeroU32,
}

impl ControlStoreConfig {
    pub(crate) fn new(tenant: &str, max_bytes: NonZeroU32) -> Result<Self, ControlError> {
        if tenant.is_empty() {
            return Err(ControlError::Invalid);
        }
        let scope = SubjectScope::new(format!("{}.teams.v1.handoff_control", hex::encode(tenant.as_bytes())))
            .map_err(|_| ControlError::Invalid)?;
        Ok(Self {
            subjects: ControlSubjects { scope },
            tenant: tenant.to_owned(),
            max_bytes,
        })
    }

    pub(crate) fn stream_name(&self) -> String {
        format!("HANDOFF_CONTROL_{}", hex::encode(self.tenant.as_bytes()))
    }

    pub(crate) fn snapshot_bucket_name(&self) -> String {
        format!("HANDOFF_CONTROL_SNAPSHOTS_{}", hex::encode(self.tenant.as_bytes()))
    }

    pub(crate) fn stream_config(&self) -> stream::Config {
        stream::Config {
            name: self.stream_name(),
            subjects: vec![format!("{}*.*.*.events", self.subjects.scope.as_prefix())],
            retention: stream::RetentionPolicy::Limits,
            storage: stream::StorageType::File,
            discard: stream::DiscardPolicy::New,
            max_bytes: i64::from(self.max_bytes.get()),
            max_messages: -1,
            max_messages_per_subject: -1,
            deny_delete: true,
            deny_purge: true,
            allow_atomic_publish: true,
            ..Default::default()
        }
    }

    pub(crate) fn snapshot_config(&self) -> kv::Config {
        kv::Config {
            bucket: self.snapshot_bucket_name(),
            history: 1,
            max_bytes: i64::from(self.max_bytes.get()),
            max_value_size: self.max_bytes.get().min(i32::MAX as u32) as i32,
            storage: stream::StorageType::File,
            ..Default::default()
        }
    }
}

pub(crate) fn validate_history(required: &stream::Config, actual: &stream::Config) -> Result<(), ControlError> {
    crate::profile::validate_history(required, actual).map_err(|_| ControlError::Unavailable)
}

pub(crate) fn validate_snapshots(required: &kv::Config, actual: &stream::Config) -> Result<(), ControlError> {
    crate::profile::validate_snapshots(required, actual).map_err(|_| ControlError::Unavailable)
}
