use std::sync::Arc;

use async_nats::jetstream;
use chrono::{DateTime, Utc};
use trogon_nats::RequestClient;
use trogon_sandbox_contract::{CredentialId, CredentialProvider, TenantId, TokenId};
use trogon_sandbox_credential_broker::{
    CredentialMaterial, CredentialStore, EnvelopeKms, InProcessKey, NatsKvCredentialStore,
};
use trogon_sandbox_credential_client::CredentialClient;

use crate::constants::ADMIN_REVOKE_REASON;
use crate::{AdminError, Console};

fn open_store(js: jetstream::Context, key: InProcessKey) -> NatsKvCredentialStore {
    NatsKvCredentialStore::new(js, Arc::new(EnvelopeKms::new(key)))
}

/// Stores `material_json`, the credential's JSON, as a new credential.
pub async fn set(
    js: jetstream::Context,
    key: InProcessKey,
    provider: CredentialProvider,
    tenant: &TenantId,
    credential_id: &CredentialId,
    material_json: &str,
    console: &mut Console<'_>,
) -> Result<(), AdminError> {
    let material: CredentialMaterial =
        serde_json::from_str(material_json.trim()).map_err(|source| AdminError::Parse {
            what: "credential JSON",
            source,
        })?;
    open_store(js, key)
        .put_credential(provider, tenant, credential_id, &material)
        .await
        .map_err(AdminError::step("store credential"))?;
    console.err(format_args!(
        "stored credential {credential_id} for provider {provider}"
    ))
}

pub async fn list(
    js: jetstream::Context,
    key: InProcessKey,
    provider: CredentialProvider,
    console: &mut Console<'_>,
) -> Result<(), AdminError> {
    let rows = open_store(js, key)
        .list_credentials(provider)
        .await
        .map_err(AdminError::step("list credentials"))?;
    if rows.is_empty() {
        return console.out(format_args!("(no credentials for provider {provider})"));
    }
    for row in rows {
        let rotated: DateTime<Utc> = row.last_rotated.into();
        console.out(format_args!(
            "{}  last_rotated={}  version={}",
            row.credential_id,
            rotated.to_rfc3339(),
            row.version
        ))?;
    }
    Ok(())
}

pub async fn rotate(
    js: jetstream::Context,
    key: InProcessKey,
    provider: CredentialProvider,
    tenant: &TenantId,
    credential_id: &CredentialId,
    console: &mut Console<'_>,
) -> Result<(), AdminError> {
    let store = open_store(js, key);
    let material = store
        .get_material(provider, tenant, credential_id)
        .await
        .map_err(AdminError::step("load existing credential"))?;
    let version = store
        .rotate_credential(provider, tenant, credential_id, &material)
        .await
        .map_err(AdminError::step("rotate credential"))?;
    console.out(format_args!("rotated {credential_id} to version {version}"))
}

pub async fn revoke_token<C: RequestClient>(
    client: C,
    provider: CredentialProvider,
    tenant: TenantId,
    token_id: TokenId,
    console: &mut Console<'_>,
) -> Result<(), AdminError> {
    CredentialClient::new(client, provider, tenant)
        .revoke(token_id.clone(), ADMIN_REVOKE_REASON)
        .await
        .map_err(AdminError::step("revoke token"))?;
    console.out(format_args!("revoked token {token_id}"))
}
