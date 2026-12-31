use std::path::Path;

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use trogon_credential_domain::{CredentialId, CredentialKey, CredentialOwnerId};
use trogonai_proto::model_access::provider_credentials::v1alpha1::ProviderCredentialIdentityVersion;
use uuid::Uuid;

use super::{Error, ProviderEndpoint};
use crate::release_policies_file_wire::ReleasePoliciesFileWire;
use crate::{OwnerHolding, ReleasePolicySource, TenantAccount, TenantOwners};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    tenant: String,
    project: String,
    secret_ref: String,
    #[serde(default)]
    endpoint: ProviderEndpoint,
}

/// What a slot's credential id is derived from, beside its tenant and owner.
#[derive(Clone)]
pub(super) struct SlotOrigin {
    pub(super) provider_id: String,
    pub(super) base_url: String,
    pub(super) secret_ref: String,
}

impl SlotOrigin {
    /// The rule `credential_id` applies.
    pub(super) const IDENTITY_VERSION: ProviderCredentialIdentityVersion =
        ProviderCredentialIdentityVersion::PROVIDER_CREDENTIAL_IDENTITY_VERSION_V1;

    pub(super) fn credential_id(
        &self,
        tenant: &TenantAccount,
        owner: &CredentialOwnerId,
    ) -> Result<CredentialId, Error> {
        // A NUL inside a field would move the boundary between two of them.
        if self.provider_id.contains('\0') || self.base_url.contains('\0') {
            return Err(Error::Plan);
        }
        let reference: [u8; 32] = URL_SAFE_NO_PAD
            .decode(&self.secret_ref)
            .map_err(|_| Error::Plan)?
            .try_into()
            .map_err(|_| Error::Plan)?;
        // Every field before the raw reference is validated and NUL-free.
        // The domain also separates these slots from other uses of UUIDv5.
        let mut name = format!(
            "trogonai.model-access.provider-credential.v1\0{tenant}\0{owner}\0{}\0{}\0",
            self.provider_id, self.base_url
        )
        .into_bytes();
        name.extend_from_slice(&reference);
        let slot = Uuid::new_v5(&Uuid::NAMESPACE_URL, &name);
        CredentialId::new(slot.to_string()).map_err(|_| Error::Plan)
    }
}

pub(super) struct Authorized {
    plan: Plan,
    pub(super) tenant: TenantAccount,
    pub(super) key: CredentialKey,
}

impl Plan {
    pub(super) fn from_approval(tenant: &str, project: &str, reference: &str, endpoint: ProviderEndpoint) -> Self {
        Self {
            tenant: tenant.to_owned(),
            project: project.to_owned(),
            secret_ref: reference.to_owned(),
            endpoint,
        }
    }

    pub(super) fn generate(tenant: &str, project: &str, endpoint: ProviderEndpoint) -> Result<String, Error> {
        let mut random = [0_u8; 32];
        SystemRandom::new().fill(&mut random).map_err(|_| Error::Random)?;
        let plan = Self::from_approval(tenant, project, &URL_SAFE_NO_PAD.encode(random), endpoint);
        plan.identity()?;
        serde_json::to_string_pretty(&plan).map_err(|_| Error::Plan)
    }

    pub(super) fn load(path: &Path) -> Result<Self, Error> {
        let bytes = std::fs::read(path).map_err(|_| Error::Plan)?;
        serde_json::from_slice(&bytes).map_err(|_| Error::Plan)
    }

    pub(super) fn origin(&self) -> SlotOrigin {
        SlotOrigin {
            provider_id: self.endpoint.provider_id().to_owned(),
            base_url: self.endpoint.base_url(),
            secret_ref: self.secret_ref.clone(),
        }
    }

    pub(super) fn identity(&self) -> Result<(TenantAccount, CredentialKey), Error> {
        let tenant = TenantAccount::parse(&self.tenant).map_err(|_| Error::Plan)?;
        let owner = CredentialOwnerId::new(&self.project).map_err(|_| Error::Plan)?;
        let id = self.origin().credential_id(&tenant, &owner)?;
        Ok((tenant, CredentialKey::new(owner, id)))
    }

    pub(super) fn policy_document(&self) -> Result<String, Error> {
        let (_, key) = self.identity()?;
        toml::to_string(&ReleasePoliciesFileWire {
            policies: vec![self.endpoint.release_policy(&key)],
        })
        .map_err(|_| Error::Configuration)
    }

    pub(super) fn authorize(
        self,
        owners: &impl TenantOwners,
        policies: &impl ReleasePolicySource,
    ) -> Result<Authorized, Error> {
        let (tenant, key) = self.identity()?;
        if owners.holding(&tenant, key.owner_id()) != OwnerHolding::Held || !policies.is_static(&key) {
            return Err(Error::Denied);
        }
        let configured = policies.policy(&key).ok_or(Error::Denied)?;
        let (_, expected) = self
            .endpoint
            .release_policy(&key)
            .into_policy()
            .map_err(|_| Error::Configuration)?;
        if !configured.same_scope(&expected) {
            return Err(Error::Denied);
        }
        Ok(Authorized {
            plan: self,
            tenant,
            key,
        })
    }
}

// Match the directory's strict record decoding, including duplicate fields.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    tenant: String,
    secret_ref: String,
    parent_node_id: String,
    provider_id: String,
    base_url: String,
    credential_owner: String,
    credential_id: String,
}

impl Authorized {
    pub(super) fn origin(&self) -> SlotOrigin {
        self.plan.origin()
    }

    pub(super) fn entry(&self) -> Result<String, Error> {
        serde_json::to_string(&Entry {
            tenant: self.plan.tenant.clone(),
            secret_ref: self.plan.secret_ref.clone(),
            parent_node_id: self.plan.project.clone(),
            provider_id: self.plan.endpoint.provider_id().to_owned(),
            base_url: self.plan.endpoint.base_url(),
            credential_owner: self.key.owner_id().as_str().to_owned(),
            credential_id: self.key.credential_id().to_string(),
        })
        .map_err(|_| Error::Plan)
    }
}
