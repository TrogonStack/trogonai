use std::num::NonZeroU32;

use async_nats::jetstream::{kv, stream};
use trogon_decider_nats::SubjectScope;
use trogon_team_service::TeamServiceError;

use super::subjects::ToolPermissionSubjects;

/// Tenant-isolated, byte-bounded tool-permission event stream and unused snapshot bucket.
#[derive(Debug, Clone)]
pub(crate) struct ToolPermissionStoreConfig {
    pub(crate) subjects: ToolPermissionSubjects,
    tenant: String,
    capacity: NonZeroU32,
}

impl ToolPermissionStoreConfig {
    pub(crate) fn new(tenant: &str, capacity: NonZeroU32) -> Result<Self, TeamServiceError> {
        if tenant.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        let scope = SubjectScope::new(format!("{}.teams.v1.tool_permission", hex::encode(tenant.as_bytes())))
            .map_err(|_| TeamServiceError::InvalidInput)?;
        Ok(Self {
            subjects: ToolPermissionSubjects {
                tenant: tenant.to_owned(),
                scope,
            },
            tenant: tenant.to_owned(),
            capacity,
        })
    }

    pub(crate) fn stream_name(&self) -> String {
        format!("TEAM_TOOL_PERMISSION_{}", hex::encode(self.tenant.as_bytes()))
    }

    pub(crate) fn snapshot_bucket_name(&self) -> String {
        format!("TEAM_TOOL_PERMISSION_SNAPSHOTS_{}", hex::encode(self.tenant.as_bytes()))
    }

    pub(crate) fn stream_config(&self) -> stream::Config {
        stream::Config {
            name: self.stream_name(),
            subjects: vec![format!("{}*.*.*.events", self.subjects.scope.as_prefix())],
            retention: stream::RetentionPolicy::Limits,
            storage: stream::StorageType::File,
            discard: stream::DiscardPolicy::New,
            max_bytes: i64::from(self.capacity.get()),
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
            max_bytes: i64::from(self.capacity.get()),
            max_value_size: self.capacity.get().min(i32::MAX as u32) as i32,
            storage: stream::StorageType::File,
            ..Default::default()
        }
    }
}

pub(crate) fn validate_history(required: &stream::Config, actual: &stream::Config) -> Result<(), TeamServiceError> {
    crate::profile::validate_history(required, actual).map_err(|_| TeamServiceError::Unavailable)
}

pub(crate) fn validate_snapshots(required: &kv::Config, actual: &stream::Config) -> Result<(), TeamServiceError> {
    crate::profile::validate_snapshots(required, actual).map_err(|_| TeamServiceError::Unavailable)
}
