//! Read-only Provider Settings lookup on the PLATFORM account.
//! The Console relay must be restricted to subjects carrying its admitted
//! tenant and person. Identity is never taken from the request body or headers.

use std::path::{Path, PathBuf};

use grpc_nats_micro::{ContentType, ServiceFault};
use serde::Deserialize;
use trogon_credential_domain::CredentialOwnerId;
use trogon_identity_types::SubjectPrincipal;
use trogon_provider_gateway::provider_connection::custody_inventory::ProviderCustodyInventory;
use trogon_secrets_client::TenantAccount;
use trogonai_proto::google::rpc::Code;
use trogonai_proto::model_access::provider_management::v1alpha1::{
    CredentialOption, ListEligibleCredentialsRequest, ListEligibleCredentialsResponse,
};

use crate::connection_approval::{Approval, Endpoint};
use crate::settings_rpc::{self, Caller, SettingsError, fault, unavailable};

const SERVICE: &str = "ProviderCredentialService";
pub(crate) const METHOD: &str = "ListEligibleCredentials";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    #[serde(default)]
    readers: Vec<Reader>,
    // The same registrations file can be mounted read-only by both services.
    #[serde(default)]
    registrations: Vec<Approval>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reader {
    tenant: String,
    person: String,
    project: String,
}

impl Policy {
    async fn load(path: &Path) -> Result<Self, SettingsError> {
        let policy: Self = settings_rpc::load_policy(path).await?;
        for row in &policy.readers {
            TenantAccount::parse(&row.tenant).map_err(|_| SettingsError::Policy)?;
            SubjectPrincipal::from_tokens("person", &row.person).map_err(|_| SettingsError::Policy)?;
            CredentialOwnerId::new(&row.project).map_err(|_| SettingsError::Policy)?;
        }
        Approval::validate_all(&policy.registrations)?;
        let mut slots = std::collections::HashSet::new();
        for row in &policy.registrations {
            if row.endpoint != Endpoint::OpenAi
                && !slots.insert((&row.tenant, &row.person, &row.project, &row.secret_ref))
            {
                return Err(SettingsError::Policy);
            }
        }
        Ok(policy)
    }

    fn options(&self, caller: &Caller, scope: &ListEligibleCredentialsRequest) -> Option<Vec<CredentialOption>> {
        if scope.provider_id == "bedrock" {
            let options: Vec<_> = self
                .registrations
                .iter()
                .filter(|row| {
                    row.tenant == caller.tenant.as_str()
                        && row.person == caller.person.id().as_str()
                        && row.project == scope.parent_node_id
                        && row.endpoint != Endpoint::OpenAi
                        && row.endpoint.base_url() == scope.base_url
                })
                .map(|row| CredentialOption {
                    secret_ref: row.secret_ref.clone(),
                    display_name: row.display_name.clone().unwrap_or_else(|| row.connection_id.clone()),
                    connection_id: row.connection_id.clone(),
                    served_model: row.served_model.clone(),
                })
                .collect();
            return (!options.is_empty()).then_some(options);
        }
        (scope.provider_id == "openai"
            && scope.base_url == "https://api.openai.com/v1"
            && self.readers.iter().any(|row| {
                row.tenant == caller.tenant.as_str()
                    && row.person == caller.person.id().as_str()
                    && row.project == scope.parent_node_id
            }))
        .then(Vec::new)
    }
}

struct Directory {
    inventory: ProviderCustodyInventory,
    access: PathBuf,
}

impl Directory {
    async fn authorize(
        &self,
        caller: &Caller,
        request: &ListEligibleCredentialsRequest,
    ) -> Result<Vec<CredentialOption>, ServiceFault> {
        let policy = Policy::load(&self.access).await.map_err(|_| unavailable())?;
        policy
            .options(caller, request)
            .ok_or_else(|| fault(Code::PERMISSION_DENIED, "provider credential lookup denied"))
    }
}

impl settings_rpc::Operation for Directory {
    const SERVICE: &'static str = SERVICE;
    const METHOD: &'static str = METHOD;
    const DESCRIPTION: &'static str = "Lists eligible custody references for Provider Settings";

    async fn call(&self, caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let invalid = || ServiceFault::invalid_argument("invalid provider credential scope");
        let request: ListEligibleCredentialsRequest = encoding.decode(bytes).map_err(|_| invalid())?;
        if !(1..=256).contains(&request.parent_node_id.len())
            || !(1..=256).contains(&request.provider_id.len())
            || !(1..=2048).contains(&request.base_url.len())
        {
            return Err(invalid());
        }
        self.authorize(caller, &request).await?;
        let mut secret_refs = self
            .inventory
            .list_references(
                &caller.tenant,
                &request.parent_node_id,
                &request.provider_id,
                &request.base_url,
            )
            .await
            .map_err(|_| unavailable())?;
        let credential_options = self.authorize(caller, &request).await?;
        if request.provider_id == "bedrock" {
            secret_refs.retain(|id| credential_options.iter().any(|option| &option.secret_ref == id));
        }
        encoding
            .encode(&ListEligibleCredentialsResponse {
                secret_refs,
                credential_options,
            })
            .map_err(|_| unavailable())
    }
}

pub(crate) async fn serve(
    client: &async_nats::Client,
    access: PathBuf,
) -> Result<async_nats::service::Service, SettingsError> {
    Policy::load(&access).await?;
    let inventory = ProviderCustodyInventory::open(&async_nats::jetstream::new(client.clone()))
        .await
        .map_err(|_| SettingsError::Inventory)?;
    settings_rpc::serve(client, Directory { inventory, access }).await
}

#[cfg(test)]
mod tests;
