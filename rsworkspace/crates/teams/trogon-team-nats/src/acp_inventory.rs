//! Only the ACP provisioner may issue native Session records for a caller.

use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream::{self, kv};
use serde::{Deserialize, Serialize};
use trogon_nats::{
    NatsToken,
    jetstream::{JetStreamKeyValueDeleteExpectRevision, JetStreamKeyValueUpdate},
};
use trogon_team_service::TeamServiceError;

use crate::{
    authority::Authority,
    constants::{ACP_SESSION_VERSION, TEAM_ACP_SESSIONS, VALUE_LIMIT},
    inventory_id::exact_id,
};

/// Trusted ACP Session owner facts written by the authenticated provisioner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvisionedAcpSession {
    /// Verified NATS account associated with this logical tenant.
    pub broker_account: String,
    pub tenant_id: String,
    pub project_id: String,
    pub agent_id: String,
    pub agent_revision: u64,
    pub namespace: String,
    /// Provider-facing Session id.
    pub session_id: String,
    pub installation_id: String,
    pub native_session_id: String,
    pub caller_id: String,
    pub collaboration_ref: String,
    /// Exclusive UTC deadline in milliseconds since the Unix epoch.
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AcpSessionRecord {
    version: u64,
    #[serde(deserialize_with = "deserialize_session")]
    session: ProvisionedAcpSession,
}

// Struct deserialization alone also accepts positional JSON arrays.
fn deserialize_session<'de, D: serde::Deserializer<'de>>(input: D) -> Result<ProvisionedAcpSession, D::Error> {
    struct NamedFields;
    impl<'de> serde::de::Visitor<'de> for NamedFields {
        type Value = ProvisionedAcpSession;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("named ACP Session fields")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            ProvisionedAcpSession::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    input.deserialize_map(NamedFields)
}

/// Publishes, revokes, and resolves ACP Session owners in `TEAM_ACP_SESSIONS`.
///
/// Give the ACP provisioner write access and Session and Team hosts read access.
pub struct AcpSessionInventory {
    store: Authority,
}

impl AcpSessionInventory {
    /// Opens the native `TEAM_ACP_SESSIONS` bucket and refuses an unsafe KV profile.
    pub async fn open(js: &jetstream::Context) -> Result<Self, TeamServiceError> {
        Ok(Self {
            store: Authority::open(js, TEAM_ACP_SESSIONS).await?,
        })
    }

    /// Create or confirm the immutable owner record. Exact same payload is idempotent.
    ///
    /// A different payload, an expired lease, or a revoked key is refused.
    pub async fn provision(&self, session: &ProvisionedAcpSession) -> Result<u64, TeamServiceError> {
        let desired = AcpSessionRecord::from_session(session)?;
        if desired.is_expired(unix_now_ms()?) {
            return Err(TeamServiceError::Denied);
        }
        let key = owner_key(&desired.session.tenant_id, &desired.session.caller_id);
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        if let Some(current) = self.store.read(&key).await? {
            return confirm(current, &desired);
        }
        // Revision zero excludes deleted keys too. KV create would silently
        // resurrect a revoked caller under retained Peer history.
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
    pub async fn revoke(&self, session: &ProvisionedAcpSession, revision: u64) -> Result<(), TeamServiceError> {
        if revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let expected = AcpSessionRecord::from_session(session)?;
        let key = owner_key(&expected.session.tenant_id, &expected.session.caller_id);
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision != revision || AcpSessionRecord::parse(&current.value)? != expected {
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

    /// Resolve the live, unexpired owner for this tenant and caller from the leader.
    pub async fn resolve(&self, tenant: &str, caller: &str) -> Result<(ProvisionedAcpSession, u64), TeamServiceError> {
        if !exact_id(tenant) || !exact_id(caller) {
            return Err(TeamServiceError::InvalidInput);
        }
        NatsToken::new(caller).map_err(|_| TeamServiceError::InvalidInput)?;
        let key = owner_key(tenant, caller);
        let entry = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
        let record = AcpSessionRecord::parse(&entry.value)?;
        if record.session.tenant_id != tenant || record.session.caller_id != caller {
            return Err(TeamServiceError::Denied);
        }
        if record.is_expired(unix_now_ms()?) {
            return Err(TeamServiceError::Denied);
        }
        Ok((record.session, entry.revision))
    }
}

impl ProvisionedAcpSession {
    fn validate(&self) -> Result<(), TeamServiceError> {
        if !exact_id(&self.broker_account)
            || self.agent_revision == 0
            || !exact_id(&self.tenant_id)
            || !exact_id(&self.project_id)
            || !exact_id(&self.agent_id)
            || !exact_id(&self.namespace)
            || !exact_id(&self.session_id)
            || !exact_id(&self.installation_id)
            || !exact_id(&self.native_session_id)
            || !exact_id(&self.caller_id)
            || !exact_id(&self.collaboration_ref)
            || self.expires_at_ms == 0
        {
            return Err(TeamServiceError::InvalidInput);
        }
        NatsToken::new(&self.caller_id).map_err(|_| TeamServiceError::InvalidInput)?;
        Ok(())
    }
}

impl AcpSessionRecord {
    fn from_session(session: &ProvisionedAcpSession) -> Result<Self, TeamServiceError> {
        let record = Self {
            version: ACP_SESSION_VERSION,
            session: session.clone(),
        };
        record.validate()?;
        Ok(record)
    }

    fn parse(bytes: &[u8]) -> Result<Self, TeamServiceError> {
        if bytes.trim_ascii_start().first() != Some(&b'{') {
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
        if self.version != ACP_SESSION_VERSION {
            return Err(TeamServiceError::InvalidInput);
        }
        self.session.validate()
    }

    fn is_expired(&self, now_ms: u64) -> bool {
        self.session.expires_at_ms <= now_ms
    }
}

fn confirm(current: kv::Entry, desired: &AcpSessionRecord) -> Result<u64, TeamServiceError> {
    if &AcpSessionRecord::parse(&current.value)? != desired {
        return Err(TeamServiceError::Denied);
    }
    Ok(current.revision)
}

fn owner_key(tenant: &str, caller: &str) -> String {
    format!("{}.{}", hex::encode(tenant), hex::encode(caller))
}

fn unix_now_ms() -> Result<u64, TeamServiceError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| TeamServiceError::Unavailable)
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).map_err(|_| TeamServiceError::Unavailable))
}

#[cfg(test)]
mod tests;
