//! Exact, domain-separated digests for one Ready launch and one primary
//! model approval. Owners hash these pins into protected attempt history;
//! the digests never carry secrets, JSON or runtime lease state.

use buffa::Message as _;
use sha2::{Digest as _, Sha256};

use super::super::{
    ApprovedPrimaryAccess, ModelDriverRef, NatsToken, ReadyLaunch, SessionKey, SubjectPrincipal, TenantAccount,
};
use crate::provider_connection::validation::session::GrantError;

use super::constants::{LAUNCH_DOMAIN, PRIMARY_DOMAIN};

/// Stable primary-approval pins without the live watch or deadline.
#[derive(Clone)]
pub struct PrimaryAccessPins {
    pub tenant: TenantAccount,
    pub key: SessionKey,
    pub attempt: String,
    pub reader: SubjectPrincipal,
    pub audience: NatsToken,
    pub plan_digest: [u8; 32],
    pub model: String,
    pub driver: ModelDriverRef,
}

impl From<&ApprovedPrimaryAccess> for PrimaryAccessPins {
    fn from(access: &ApprovedPrimaryAccess) -> Self {
        Self {
            tenant: access.tenant.clone(),
            key: access.key.clone(),
            attempt: access.attempt.clone(),
            reader: access.reader.clone(),
            audience: access.audience.clone(),
            plan_digest: access.plan_digest,
            model: access.model.clone(),
            driver: access.driver.clone(),
        }
    }
}

fn put_str(digest: &mut Sha256, field: &str) {
    digest.update((field.len() as u64).to_be_bytes());
    digest.update(field.as_bytes());
}

fn put_bytes(digest: &mut Sha256, field: &[u8]) {
    digest.update((field.len() as u64).to_be_bytes());
    digest.update(field);
}

fn put_session(digest: &mut Sha256, tenant: &TenantAccount, key: &SessionKey, attempt: &str) {
    put_str(digest, tenant.as_str());
    put_str(digest, key.namespace().as_str());
    put_str(digest, key.session_id());
    put_str(digest, attempt);
}

fn require_driver(driver: &ModelDriverRef) -> Result<(), GrantError> {
    let id = driver
        .driver_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or(GrantError::Denied)?;
    let version = driver
        .version
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or(GrantError::Denied)?;
    if id.len() > 128 || version.len() > 128 {
        return Err(GrantError::Denied);
    }
    let definition = driver.definition_digest.as_option().ok_or(GrantError::Denied)?;
    if definition.algorithm != "sha256" || definition.value.len() != 32 {
        return Err(GrantError::Denied);
    }
    let contract = driver.translation_contract.as_option().ok_or(GrantError::Denied)?;
    if contract.message_type.is_empty()
        || contract.message_type.len() > 512
        || contract.version.is_empty()
        || contract.version.len() > 128
    {
        return Err(GrantError::Denied);
    }
    let contract_digest = contract.definition_digest.as_option().ok_or(GrantError::Denied)?;
    if contract_digest.algorithm != "sha256" || contract_digest.value.len() != 32 {
        return Err(GrantError::Denied);
    }
    Ok(())
}

/// Digest of every Ready launch measurement and both public keys.
pub(super) fn launch_digest(launch: &ReadyLaunch) -> Result<[u8; 32], GrantError> {
    if launch.supervisor_key.is_weak()
        || launch.confirmation_key.is_weak()
        || launch.supervisor_key == launch.confirmation_key
        || launch.execution_subject.trim().is_empty()
        || launch.attempt.is_empty()
    {
        return Err(GrantError::Denied);
    }
    let mut digest = Sha256::new();
    digest.update(LAUNCH_DOMAIN);
    put_session(&mut digest, &launch.tenant, &launch.key, &launch.attempt);
    put_str(&mut digest, &launch.execution_subject);
    for field in [
        &launch.start_digest,
        &launch.host_artifact_digest,
        &launch.supervisor_artifact_digest,
        &launch.product_artifact_digest,
        &launch.adapter_artifact_digest,
        launch.supervisor_key.as_bytes(),
        launch.confirmation_key.as_bytes(),
    ] {
        digest.update(field);
    }
    Ok(digest.finalize().into())
}

/// Digest of the exact primary model approval pins for one attempt.
pub(super) fn primary_digest(access: &PrimaryAccessPins) -> Result<[u8; 32], GrantError> {
    if access.attempt.is_empty() || access.model.is_empty() {
        return Err(GrantError::Denied);
    }
    require_driver(&access.driver)?;
    let mut digest = Sha256::new();
    digest.update(PRIMARY_DOMAIN);
    put_session(&mut digest, &access.tenant, &access.key, &access.attempt);
    put_str(&mut digest, &access.reader.to_string());
    put_str(&mut digest, access.audience.as_str());
    digest.update(access.plan_digest);
    put_str(&mut digest, &access.model);
    put_bytes(&mut digest, &access.driver.encode_to_vec());
    Ok(digest.finalize().into())
}

#[cfg(test)]
mod tests;
