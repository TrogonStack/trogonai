use std::num::NonZeroU32;

use async_nats::jetstream::{kv, stream};
use trogon_decider_nats::SubjectScope;
use trogonai_proto::teams::TenantId;

use super::{RolePolicyStoreError, subjects::RolePolicySubjects};

/// Separate, byte-bounded role-policy event stream and snapshot bucket per tenant.
#[derive(Debug, Clone)]
pub struct RolePolicyStoreConfig {
    pub(super) subjects: RolePolicySubjects,
    max_bytes: NonZeroU32,
}

impl RolePolicyStoreConfig {
    pub fn new(tenant: TenantId, max_bytes: NonZeroU32) -> Result<Self, RolePolicyStoreError> {
        if tenant.value.is_empty() {
            return Err(RolePolicyStoreError::EmptyTenant);
        }
        let scope = SubjectScope::new(format!("{}.teams.v1.role_policy", hex::encode(&tenant.value)))?;
        Ok(Self {
            subjects: RolePolicySubjects { tenant, scope },
            max_bytes,
        })
    }

    pub fn tenant(&self) -> &TenantId {
        &self.subjects.tenant
    }

    pub fn stream_name(&self) -> String {
        format!("TEAM_ROLE_POLICY_{}", hex::encode(&self.tenant().value))
    }

    pub fn snapshot_bucket_name(&self) -> String {
        format!("TEAM_ROLE_POLICY_SNAPSHOTS_{}", hex::encode(&self.tenant().value))
    }

    pub fn stream_config(&self) -> stream::Config {
        stream::Config {
            name: self.stream_name(),
            // Match one project, team, Agent and pinned revision.
            subjects: vec![format!("{}*.*.*.*.events", self.subjects.scope.as_prefix())],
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
