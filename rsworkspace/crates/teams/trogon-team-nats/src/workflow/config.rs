use std::num::NonZeroU32;

use async_nats::jetstream::{kv, stream};
use trogon_decider_nats::SubjectScope;
use trogonai_proto::teams::TenantId;

use super::{WorkflowStoreError, subjects::WorkflowSubjects};

/// Separate, byte-bounded workflow event stream and snapshot bucket per tenant.
#[derive(Debug, Clone)]
pub struct WorkflowStoreConfig {
    pub(super) subjects: WorkflowSubjects,
    max_bytes: NonZeroU32,
}

impl WorkflowStoreConfig {
    pub fn new(tenant: TenantId, max_bytes: NonZeroU32) -> Result<Self, WorkflowStoreError> {
        if tenant.value.is_empty() {
            return Err(WorkflowStoreError::EmptyTenant);
        }
        let scope = SubjectScope::new(format!("{}.teams.v1.workflow", hex::encode(&tenant.value)))?;
        Ok(Self {
            subjects: WorkflowSubjects { tenant, scope },
            max_bytes,
        })
    }

    pub fn tenant(&self) -> &TenantId {
        &self.subjects.tenant
    }

    pub fn stream_name(&self) -> String {
        format!("TEAM_WORKFLOW_{}", hex::encode(&self.tenant().value))
    }

    pub fn snapshot_bucket_name(&self) -> String {
        format!("TEAM_WORKFLOW_SNAPSHOTS_{}", hex::encode(&self.tenant().value))
    }

    pub fn stream_config(&self) -> stream::Config {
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

    pub fn snapshot_config(&self) -> kv::Config {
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
