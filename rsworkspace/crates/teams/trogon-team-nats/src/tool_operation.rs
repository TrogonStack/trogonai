//! Only the trusted execution owner may issue immutable tool-operation records.

use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream::{self, kv};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use trogon_nats::{
    NatsToken,
    jetstream::{JetStreamKeyValueDeleteExpectRevision, JetStreamKeyValueUpdate},
};
use trogon_team_service::TeamServiceError;

use crate::{
    authority::Authority,
    constants::{TEAM_TOOL_OPERATIONS, TOOL_OPERATION_VERSION, VALUE_LIMIT},
    inventory_id::exact_id,
};

use crate::constants::OPERATION_ID_DOMAIN;
mod scope;

/// Trusted tool-operation facts written by the authenticated execution owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvisionedToolOperation {
    /// Verified NATS account associated with this logical tenant.
    pub broker_account: String,
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub agent_id: String,
    pub agent_revision: u64,
    pub managed_session_id: String,
    pub native_session_id: String,
    pub installation_id: String,
    pub caller_id: String,
    pub peer_id: String,
    pub connector_id: String,
    pub generation: u64,
    pub handoff_id: String,
    pub attachment_id: String,
    pub reserved_turn: u64,
    pub tool_call_id: String,
    /// Host-verified constrained operation name. Never a free-form prompt.
    pub operation_name: String,
    /// Lowercase hex SHA-256 of the trusted operation identity bytes.
    pub operation_digest: String,
    /// Lowercase hex SHA-256 of the trusted argument identity bytes.
    pub arguments_digest: String,
    /// Exclusive UTC deadline in milliseconds since the Unix epoch.
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolOperationRecord {
    version: u64,
    #[serde(deserialize_with = "deserialize_operation")]
    operation: ProvisionedToolOperation,
}

// Struct deserialization alone also accepts positional JSON arrays.
fn deserialize_operation<'de, D: serde::Deserializer<'de>>(input: D) -> Result<ProvisionedToolOperation, D::Error> {
    struct NamedFields;
    impl<'de> serde::de::Visitor<'de> for NamedFields {
        type Value = ProvisionedToolOperation;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("named tool-operation fields")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            ProvisionedToolOperation::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    input.deserialize_map(NamedFields)
}

/// Publishes, revokes, and resolves trusted tool operations in `TEAM_TOOL_OPERATIONS`.
///
/// Give the trusted execution owner write access and Session hosts read access.
pub struct ToolOperationInventory {
    store: Authority,
}

impl ToolOperationInventory {
    /// Opens the native `TEAM_TOOL_OPERATIONS` bucket and refuses an unsafe KV profile.
    pub async fn open(js: &jetstream::Context) -> Result<Self, TeamServiceError> {
        Ok(Self {
            store: Authority::open(js, TEAM_TOOL_OPERATIONS).await?,
        })
    }

    /// Create or confirm the immutable owner record. Exact same payload is idempotent.
    ///
    /// A different payload, an expired lease, or a revoked key is refused.
    pub async fn provision(&self, operation: &ProvisionedToolOperation) -> Result<u64, TeamServiceError> {
        let desired = ToolOperationRecord::from_operation(operation)?;
        if desired.is_expired(unix_now_ms()?) {
            return Err(TeamServiceError::Denied);
        }
        let key = desired.operation.operation_id()?;
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        if let Some(current) = self.store.read(&key).await? {
            return confirm(current, &desired);
        }
        // Revision zero excludes deleted keys too. KV create would silently
        // resurrect a revoked operation under retained Peer history.
        match JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), 0).await {
            Ok(revision) => Ok(revision),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                let current = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
                confirm(current, &desired)
            }
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Remove the owner only when the observed record still matches and the revision holds.
    ///
    /// Retained delete markers keep the key unique forever.
    pub async fn revoke(&self, operation: &ProvisionedToolOperation, revision: u64) -> Result<(), TeamServiceError> {
        if revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let expected = ToolOperationRecord::from_operation(operation)?;
        let key = expected.operation.operation_id()?;
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision != revision || ToolOperationRecord::parse(&current.value)? != expected {
            return Err(TeamServiceError::Conflict);
        }
        match JetStreamKeyValueDeleteExpectRevision::delete_expect_revision(self.store.bucket(), &key, Some(revision))
            .await
        {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => Err(TeamServiceError::Conflict),
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Resolve the live, unexpired owner for this opaque operation id from the leader.
    pub async fn resolve(&self, operation_id: &str) -> Result<(ProvisionedToolOperation, u64), TeamServiceError> {
        if !is_sha256_hex(operation_id) {
            return Err(TeamServiceError::InvalidInput);
        }
        let entry = self.store.read(operation_id).await?.ok_or(TeamServiceError::Denied)?;
        let record = ToolOperationRecord::parse(&entry.value)?;
        if record.operation.operation_id()? != operation_id {
            return Err(TeamServiceError::Denied);
        }
        if record.is_expired(unix_now_ms()?) {
            return Err(TeamServiceError::Denied);
        }
        Ok((record.operation, entry.revision))
    }
}

impl ProvisionedToolOperation {
    /// Derive the attachment ID from the trusted reserved turn and both Agent
    /// revisions. This reproduces the Team host's review attachment binding.
    pub fn attachment_pin(
        connector_id: &str,
        generation: u64,
        attempt: u32,
        sender_agent: &str,
        sender_revision: u64,
        recipient_revision: u64,
    ) -> Result<String, TeamServiceError> {
        if !exact_id(connector_id)
            || !exact_id(sender_agent)
            || generation == 0
            || attempt == 0
            || sender_revision == 0
            || recipient_revision == 0
        {
            return Err(TeamServiceError::InvalidInput);
        }
        let pin = format!(
            "{}.{generation}.{attempt}.{}.{sender_revision}.{recipient_revision}",
            hex::encode(connector_id),
            hex::encode(sender_agent)
        );
        Ok(hex::encode(Sha256::digest(pin.as_bytes())))
    }

    /// Opaque lowercase-hex operation id. Stable for identity; digests and name ignored.
    pub fn operation_id(&self) -> Result<String, TeamServiceError> {
        self.validate()?;
        let mut hash = Sha256::new();
        absorb(&mut hash, OPERATION_ID_DOMAIN);
        for field in [
            self.tenant_id.as_str(),
            self.project_id.as_str(),
            self.team_id.as_str(),
            self.caller_id.as_str(),
            self.handoff_id.as_str(),
            self.attachment_id.as_str(),
        ] {
            absorb(&mut hash, field.as_bytes());
        }
        absorb(&mut hash, &self.reserved_turn.to_be_bytes());
        absorb(&mut hash, self.tool_call_id.as_bytes());
        Ok(hex::encode(hash.finalize()))
    }

    fn validate(&self) -> Result<(), TeamServiceError> {
        if !exact_id(&self.broker_account)
            || self.agent_revision == 0
            || self.generation == 0
            || self.reserved_turn == 0
            || self.expires_at_ms == 0
            || !exact_id(&self.tenant_id)
            || !exact_id(&self.project_id)
            || !exact_id(&self.team_id)
            || !exact_id(&self.agent_id)
            || !exact_id(&self.managed_session_id)
            || !exact_id(&self.native_session_id)
            || !exact_id(&self.installation_id)
            || !exact_id(&self.caller_id)
            || !exact_id(&self.peer_id)
            || !exact_id(&self.connector_id)
            || !exact_id(&self.handoff_id)
            || !exact_id(&self.attachment_id)
            || !exact_id(&self.tool_call_id)
            || !exact_id(&self.operation_name)
            || !self
                .operation_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'/'))
            || !is_sha256_hex(&self.operation_digest)
            || !is_sha256_hex(&self.arguments_digest)
        {
            return Err(TeamServiceError::InvalidInput);
        }
        NatsToken::new(&self.caller_id).map_err(|_| TeamServiceError::InvalidInput)?;
        Ok(())
    }
}

impl ToolOperationRecord {
    fn from_operation(operation: &ProvisionedToolOperation) -> Result<Self, TeamServiceError> {
        let record = Self {
            version: TOOL_OPERATION_VERSION,
            operation: operation.clone(),
        };
        record.validate()?;
        Ok(record)
    }

    fn parse(bytes: &[u8]) -> Result<Self, TeamServiceError> {
        if bytes.len() > VALUE_LIMIT || bytes.trim_ascii_start().first() != Some(&b'{') {
            return Err(TeamServiceError::InvalidInput);
        }
        let record: Self = serde_json::from_slice(bytes).map_err(|_| TeamServiceError::InvalidInput)?;
        record.validate()?;
        Ok(record)
    }

    fn encode(&self) -> Result<Vec<u8>, TeamServiceError> {
        serde_json::to_vec(self).map_err(|_| TeamServiceError::Unavailable)
    }

    fn validate(&self) -> Result<(), TeamServiceError> {
        if self.version != TOOL_OPERATION_VERSION {
            return Err(TeamServiceError::InvalidInput);
        }
        self.operation.validate()?;
        Ok(())
    }

    fn is_expired(&self, now_ms: u64) -> bool {
        self.operation.expires_at_ms <= now_ms
    }
}

fn confirm(current: kv::Entry, desired: &ToolOperationRecord) -> Result<u64, TeamServiceError> {
    if &ToolOperationRecord::parse(&current.value)? != desired {
        return Err(TeamServiceError::Denied);
    }
    Ok(current.revision)
}

fn absorb(hash: &mut Sha256, value: &[u8]) {
    hash.update((value.len() as u64).to_be_bytes());
    hash.update(value);
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn unix_now_ms() -> Result<u64, TeamServiceError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| TeamServiceError::Unavailable)
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).map_err(|_| TeamServiceError::Unavailable))
}

#[cfg(test)]
mod tests;
