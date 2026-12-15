use std::path::Path;

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_credential_domain::{
    CredentialIdentity, CredentialKind, CredentialOwnerId, CredentialScope, SourceIntegrationId, SourceKind,
};

use super::Error;
use crate::release_policies_file_wire::ReleasePoliciesFileWire;
use crate::release_policy_wire::ReleasePolicyWire;
use crate::{OwnerHolding, ReleasePolicySource, TenantAccount, TenantOwners};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    tenant: String,
    project: String,
    secret_ref: String,
}

pub(super) struct Authorized {
    plan: Plan,
    pub(super) identity: CredentialIdentity,
}

impl Plan {
    pub(super) fn from_approval(tenant: &str, project: &str, reference: &str) -> Self {
        Self {
            tenant: tenant.to_owned(),
            project: project.to_owned(),
            secret_ref: reference.to_owned(),
        }
    }

    pub(super) fn generate(tenant: &str, project: &str) -> Result<String, Error> {
        let mut random = [0_u8; 32];
        SystemRandom::new().fill(&mut random).map_err(|_| Error::Random)?;
        let plan = Self::from_approval(tenant, project, &URL_SAFE_NO_PAD.encode(random));
        plan.identity()?;
        serde_json::to_string_pretty(&plan).map_err(|_| Error::Plan)
    }

    pub(super) fn load(path: &Path) -> Result<Self, Error> {
        let bytes = std::fs::read(path).map_err(|_| Error::Plan)?;
        serde_json::from_slice(&bytes).map_err(|_| Error::Plan)
    }

    pub(super) fn identity(&self) -> Result<(TenantAccount, CredentialIdentity), Error> {
        let tenant = TenantAccount::parse(&self.tenant).map_err(|_| Error::Plan)?;
        let owner = CredentialOwnerId::new(&self.project).map_err(|_| Error::Plan)?;
        let reference: [u8; 32] = URL_SAFE_NO_PAD
            .decode(&self.secret_ref)
            .map_err(|_| Error::Plan)?
            .try_into()
            .map_err(|_| Error::Plan)?;
        // The policy addresses a single tenant and reference even if the project changes hands.
        let slot = Sha256::new()
            .chain_update(tenant.as_str())
            .chain_update(reference)
            .finalize();
        let integration = SourceIntegrationId::new(URL_SAFE_NO_PAD.encode(slot)).map_err(|_| Error::Plan)?;
        let scope = CredentialScope::integration(owner, SourceKind::OpenAi, integration);
        Ok((tenant, CredentialIdentity::derive(scope, CredentialKind::SecretToken)))
    }

    pub(super) fn policy_document(&self) -> Result<String, Error> {
        let (_, identity) = self.identity()?;
        toml::to_string(&ReleasePoliciesFileWire {
            policies: vec![ReleasePolicyWire::for_openai(&identity.key())],
        })
        .map_err(|_| Error::Configuration)
    }

    pub(super) fn authorize(
        self,
        owners: &impl TenantOwners,
        policies: &impl ReleasePolicySource,
    ) -> Result<Authorized, Error> {
        let (tenant, identity) = self.identity()?;
        if owners.holding(&tenant, identity.owner_id()) != OwnerHolding::Held {
            return Err(Error::Denied);
        }
        let configured = policies.policy(&identity.key()).ok_or(Error::Denied)?;
        let (_, expected) = ReleasePolicyWire::for_openai(&identity.key())
            .into_policy()
            .map_err(|_| Error::Configuration)?;
        if !configured.same_scope(&expected) {
            return Err(Error::Denied);
        }
        Ok(Authorized { plan: self, identity })
    }
}

impl Authorized {
    pub(super) fn entry(&self) -> String {
        serde_json::json!({
            "tenant": self.plan.tenant,
            "secret_ref": self.plan.secret_ref,
            "parent_node_id": self.plan.project,
            "provider_id": "openai",
            "base_url": "https://api.openai.com/v1",
            "credential_owner": self.identity.owner_id().as_str(),
            "credential_id": self.identity.id().to_string(),
        })
        .to_string()
    }
}
