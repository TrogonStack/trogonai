//! Resolve provider settings against the custodian's scoped, write-once inventory.

mod constants;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use async_nats::HeaderMap;
use async_nats::header::{NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_EXPECTED_STREAM};
use async_nats::jetstream::{
    Context,
    message::StreamMessage,
    stream::{Config, RawMessageErrorKind, Stream},
};
use serde::{Deserialize, Serialize};
use trogon_credential_domain::{CredentialId, CredentialKey, CredentialOwnerId};
use trogon_decider_nats::require_protected_history;
use trogon_secrets_client::TenantAccount;
use trogonai_proto::model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};
use trogonai_proto::secrets::v1alpha1::SecretRef;

use self::constants::MAX_TENANT_ENTRIES;
use super::commands::domain::Sha256Digest;
use super::commands::{ProviderConnectionState, validate_state};
use super::constants::{CUSTODY_PREFIX, CUSTODY_STREAM, CUSTODY_SUBJECTS, MAX_CUSTODY_RECORD_BYTES};
use super::credential_release::{ModelCredentialBinding, ModelCredentialMapping, ModelCredentialMappings};

/// Non-secret metadata published by the workload administering existing custody keys.
/// The stream's write permission belongs to that workload alone.
#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CustodyEntry {
    tenant: String,
    secret_ref: String,
    parent_node_id: String,
    provider_id: String,
    base_url: String,
    credential_owner: String,
    credential_id: String,
}

/// Scoped metadata for importing an enrolled credential reference in Provider Settings.
#[derive(Serialize)]
pub struct ProviderCredentialMetadata {
    schema_version: u8,
    parent_node_id: String,
    provider_id: String,
    base_url: String,
    secret_ref: String,
}

impl From<CustodyEntry> for ProviderCredentialMetadata {
    fn from(entry: CustodyEntry) -> Self {
        Self {
            schema_version: 1,
            parent_node_id: entry.parent_node_id,
            provider_id: entry.provider_id,
            base_url: entry.base_url,
            secret_ref: entry.secret_ref,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CustodyInventoryError {
    #[error("could not access the provider credential custody inventory")]
    Unavailable,
    #[error("the provider credential custody stream does not meet its protection contract")]
    Topology,
    #[error("the provider credential custody entry is invalid")]
    InvalidEntry,
    #[error("custody has no eligible provider credential for this route")]
    Denied,
    #[error("could not confirm publication of the custody entry; retry with the same entry")]
    PublishUnconfirmed,
}

pub struct ProviderCustodyInventory {
    context: Context,
    stream: Stream,
}

impl ProviderCustodyInventory {
    pub async fn open(context: &Context) -> Result<Self, CustodyInventoryError> {
        let stream = context
            .get_stream(CUSTODY_STREAM)
            .await
            .map_err(|_| CustodyInventoryError::Unavailable)?;
        check_config(&stream.cached_info().config)?;
        Ok(Self {
            context: context.clone(),
            stream,
        })
    }

    /// Read the Provider Settings metadata for one reference with the operator's
    /// protected inventory access.
    pub async fn export_metadata(
        &self,
        tenant: &TenantAccount,
        reference: &str,
    ) -> Result<ProviderCredentialMetadata, CustodyInventoryError> {
        let entry = self.read_reference(tenant, reference).await?;
        Ok(entry.into())
    }

    /// List references for one authorized route. The caller supplies the trusted
    /// tenant and scope. Never return partial results for an invalid or oversized inventory.
    pub async fn list_references(
        &self,
        tenant: &TenantAccount,
        parent_node_id: &str,
        provider_id: &str,
        base_url: &str,
    ) -> Result<Vec<String>, CustodyInventoryError> {
        validate_scope(parent_node_id, provider_id, base_url)?;
        self.check_stream().await?;
        let filter = format!("{CUSTODY_PREFIX}.{tenant}.*");
        let mut entries = BTreeMap::new();
        let mut next = 1;
        loop {
            let message = match self.stream.get_first_raw_message_by_subject(&filter, next).await {
                Ok(message) => message,
                Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => break,
                Err(_) => return Err(CustodyInventoryError::Unavailable),
            };
            if entries.len() >= MAX_TENANT_ENTRIES || message.sequence < next {
                return Err(CustodyInventoryError::Unavailable);
            }
            next = message
                .sequence
                .checked_add(1)
                .ok_or(CustodyInventoryError::Unavailable)?;
            let entry = CustodyEntry::decode(&message)?;
            if entry.tenant != tenant.as_str() {
                return Err(CustodyInventoryError::Denied);
            }
            let matches = entry.parent_node_id == parent_node_id
                && entry.provider_id == provider_id
                && entry.base_url == base_url;
            if entries.insert(entry.secret_ref, matches).is_some() {
                return Err(CustodyInventoryError::InvalidEntry);
            }
        }
        Ok(entries
            .into_iter()
            .filter_map(|(reference, matches)| matches.then_some(reference))
            .collect())
    }

    /// Returns only the mapping for this trusted tenant and exact decoded binding.
    pub async fn resolve(
        &self,
        binding: &ModelCredentialBinding,
        state: &ProviderConnectionState,
    ) -> Result<ModelCredentialMappings, CustodyInventoryError> {
        validate_state(state.as_ref()).map_err(|_| CustodyInventoryError::Denied)?;
        let denied = CustodyInventoryError::Denied;
        let Some(state_v1::state::State::Present(connection)) = state.state.as_ref() else {
            return Err(denied);
        };
        let expected_lifecycle = match connection.lifecycle.as_known() {
            Some(v1alpha1::ProviderConnectionLifecycle::Pending) => v1alpha1::CredentialBindingLifecycle::Pending,
            Some(v1alpha1::ProviderConnectionLifecycle::Active) => v1alpha1::CredentialBindingLifecycle::Active,
            _ => return Err(denied),
        };
        if !connection
            .id
            .as_option()
            .is_some_and(|id| id.value == binding.connection_id().as_str())
        {
            return Err(denied);
        }
        let config = connection
            .configuration
            .as_option()
            .ok_or(CustodyInventoryError::Denied)?;
        if config.access_scope.as_known() != Some(v1alpha1::ProviderAccessScope::Managed) {
            return Err(denied);
        }
        let candidate = connection
            .bindings
            .iter()
            .filter(|state| state.lifecycle.as_known() == Some(expected_lifecycle))
            .filter_map(|state| state.binding.as_option())
            .find(|item| {
                item.id
                    .as_option()
                    .is_some_and(|id| id.value == binding.binding_id().as_str())
            })
            .ok_or(CustodyInventoryError::Denied)?;
        let auth = candidate
            .configuration
            .as_option()
            .and_then(|config| config.authentication.as_ref());
        let Some(v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(key)) = auth else {
            return Err(denied);
        };
        if !stored_api_key_authorization_supported(key.authorization.as_known()) {
            return Err(denied);
        }
        let secret_ref = &key.secret_ref.as_option().ok_or(CustodyInventoryError::Denied)?.value;
        let endpoint = config
            .endpoint
            .as_option()
            .and_then(|endpoint| endpoint.endpoint.as_ref());
        let Some(v1alpha1::provider_endpoint::Endpoint::Network(endpoint)) = endpoint else {
            return Err(denied);
        };
        let record = self.read_reference(binding.tenant(), secret_ref).await?;
        if !config
            .parent
            .as_option()
            .is_some_and(|id| id.value == record.parent_node_id)
            || !config
                .provider
                .as_option()
                .is_some_and(|id| id.value == record.provider_id)
            || record.base_url != endpoint.base_url
        {
            return Err(denied);
        }
        let mapping = ModelCredentialMapping::new(
            binding.clone(),
            digest(connection.configuration_digest.as_option())?,
            digest(candidate.configuration_digest.as_option())?,
            SecretRef {
                id: record.secret_ref.clone(),
            },
            record.credential()?,
        )
        .map_err(|_| CustodyInventoryError::Denied)?;
        ModelCredentialMappings::new([mapping]).map_err(|_| CustodyInventoryError::Denied)
    }

    /// A custodian can provision an already enrolled key. An existing reference
    /// can only be retried with identical metadata.
    pub async fn publish(&self, entry: CustodyEntry) -> Result<ProviderCredentialMetadata, CustodyInventoryError> {
        let subject = entry.validated_subject()?;
        let body = serde_json::to_vec(&entry).map_err(|_| CustodyInventoryError::InvalidEntry)?;
        if body.len() > MAX_CUSTODY_RECORD_BYTES {
            return Err(CustodyInventoryError::InvalidEntry);
        }
        self.check_stream().await?;
        let mut headers = HeaderMap::new();
        headers.insert(NATS_EXPECTED_STREAM, CUSTODY_STREAM);
        headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, "0");
        if let Ok(ack) = self
            .context
            .publish_with_headers(subject.clone(), headers, body.into())
            .await
            && ack.await.is_ok()
        {
            return Ok(entry.into());
        }
        if self.read(&subject).await.is_ok_and(|stored| stored == entry) {
            return Ok(entry.into());
        }
        Err(CustodyInventoryError::PublishUnconfirmed)
    }

    async fn check_stream(&self) -> Result<(), CustodyInventoryError> {
        let info = self
            .stream
            .get_info()
            .await
            .map_err(|_| CustodyInventoryError::Unavailable)?;
        check_config(&info.config)
    }

    async fn read_reference(
        &self,
        tenant: &TenantAccount,
        reference: &str,
    ) -> Result<CustodyEntry, CustodyInventoryError> {
        let subject = subject(tenant, reference)?;
        self.check_stream().await?;
        let entry = self.read(&subject).await?;
        if entry.tenant != tenant.as_str() || entry.secret_ref != reference {
            return Err(CustodyInventoryError::Denied);
        }
        Ok(entry)
    }

    async fn read(&self, subject: &str) -> Result<CustodyEntry, CustodyInventoryError> {
        let message = self
            .stream
            .get_last_raw_message_by_subject(subject)
            .await
            .map_err(|_| CustodyInventoryError::Denied)?;
        if message.subject.as_str() != subject {
            return Err(CustodyInventoryError::Denied);
        }
        CustodyEntry::decode(&message)
    }
}

impl CustodyEntry {
    fn decode(message: &StreamMessage) -> Result<Self, CustodyInventoryError> {
        if message.payload.len() > MAX_CUSTODY_RECORD_BYTES {
            return Err(CustodyInventoryError::Denied);
        }
        let record: Self = serde_json::from_slice(&message.payload).map_err(|_| CustodyInventoryError::InvalidEntry)?;
        if record.validated_subject()? != message.subject.as_str() {
            return Err(CustodyInventoryError::Denied);
        }
        Ok(record)
    }

    fn validated_subject(&self) -> Result<String, CustodyInventoryError> {
        let tenant = TenantAccount::parse(&self.tenant).map_err(|_| CustodyInventoryError::InvalidEntry)?;
        self.credential()?;
        validate_scope(&self.parent_node_id, &self.provider_id, &self.base_url)?;
        subject(&tenant, &self.secret_ref)
    }

    fn credential(&self) -> Result<CredentialKey, CustodyInventoryError> {
        Ok(CredentialKey::new(
            CredentialOwnerId::new(&self.credential_owner).map_err(|_| CustodyInventoryError::InvalidEntry)?,
            CredentialId::new(&self.credential_id).map_err(|_| CustodyInventoryError::InvalidEntry)?,
        ))
    }
}

fn stored_api_key_authorization_supported(authorization: Option<v1alpha1::AuthorizationScheme>) -> bool {
    matches!(
        authorization,
        Some(
            v1alpha1::AuthorizationScheme::BearerToken
                | v1alpha1::AuthorizationScheme::XApiKey
                | v1alpha1::AuthorizationScheme::XGoogApiKey
        )
    )
}

fn validate_scope(parent_node_id: &str, provider_id: &str, base_url: &str) -> Result<(), CustodyInventoryError> {
    let url = url::Url::parse(base_url).map_err(|_| CustodyInventoryError::InvalidEntry)?;
    if parent_node_id.is_empty()
        || provider_id.is_empty()
        || url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(CustodyInventoryError::InvalidEntry);
    }
    Ok(())
}

fn check_config(config: &Config) -> Result<(), CustodyInventoryError> {
    if config.name != CUSTODY_STREAM
        || config.subjects != [CUSTODY_SUBJECTS]
        || config.mirror.is_some()
        || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        || config.republish.is_some()
    {
        return Err(CustodyInventoryError::Topology);
    }
    require_protected_history(config).map_err(|_| CustodyInventoryError::Topology)
}

fn subject(tenant: &TenantAccount, reference: &str) -> Result<String, CustodyInventoryError> {
    if reference.len() != 43
        || !reference
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(CustodyInventoryError::InvalidEntry);
    }
    Ok(format!("{CUSTODY_PREFIX}.{tenant}.{reference}"))
}

fn digest(
    value: Option<&trogonai_proto::agents::agents::v1alpha1::Digest>,
) -> Result<Sha256Digest, CustodyInventoryError> {
    Sha256Digest::from_digest(value.ok_or(CustodyInventoryError::Denied)?).map_err(|_| CustodyInventoryError::Denied)
}
