//! Read-only Provider Settings lookup on the PLATFORM account.
//! The Console relay must be restricted to subjects carrying its admitted
//! tenant and person. Identity is never taken from the request body or headers.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use buffa::Enumeration as _;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointAdmission, EndpointHandler, MethodName, MethodNameInput,
    NamedAdmittedEndpoint, RequestMetadata, ServerSubjectPattern, ServiceDescriptor, ServiceFault, ServiceName,
    ServiceNameInput, ServiceVersion, ServiceVersionInput,
};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use trogon_credential_domain::CredentialOwnerId;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::{NatsConfig, validate_published_subject};
use trogon_provider_gateway::provider_connection::custody_inventory::ProviderCustodyInventory;
use trogon_secrets_client::TenantAccount;
use trogon_std::env::SystemEnv;
use trogonai_proto::google::rpc::{Code, Status};
use trogonai_proto::model_access::provider_management::v1alpha1::{
    ListEligibleCredentialsRequest, ListEligibleCredentialsResponse,
};
use trogonai_proto::nats::micro::v1alpha1::{ContentType as WireType, ServiceOptions};

use crate::constants::{MAX_CONTROL_RECORD_BYTES, NATS_TIMEOUT};
use crate::model_request::connect_operator;

pub(crate) const SERVICE: &str = "ProviderCredentialService";
pub(crate) const METHOD: &str = "ListEligibleCredentials";
const MAX_ACCESS_BYTES: u64 = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum DirectoryError {
    #[error("provider directory access policy unavailable or invalid")]
    Policy,
    #[error("provider directory requires an authenticated TLS connection to NATS")]
    Connection,
    #[error("provider directory could not open the protected inventory")]
    Inventory,
    #[error("provider directory endpoint is invalid")]
    Endpoint,
    #[error("provider directory could not serve requests")]
    Serve,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    readers: Vec<Reader>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reader {
    tenant: String,
    person: String,
    project: String,
}

impl Policy {
    async fn load(path: &Path) -> Result<Self, DirectoryError> {
        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|_| DirectoryError::Policy)?
            .take(MAX_ACCESS_BYTES + 1);
        let mut text = String::new();
        if file
            .read_to_string(&mut text)
            .await
            .map_err(|_| DirectoryError::Policy)?
            > MAX_ACCESS_BYTES as usize
        {
            return Err(DirectoryError::Policy);
        }
        let policy: Self = toml::from_str(&text).map_err(|_| DirectoryError::Policy)?;
        for row in &policy.readers {
            TenantAccount::parse(&row.tenant).map_err(|_| DirectoryError::Policy)?;
            SubjectPrincipal::from_tokens("person", &row.person).map_err(|_| DirectoryError::Policy)?;
            CredentialOwnerId::new(&row.project).map_err(|_| DirectoryError::Policy)?;
        }
        Ok(policy)
    }

    fn allows(&self, caller: &Caller, scope: &ListEligibleCredentialsRequest) -> bool {
        scope.provider_id == "openai"
            && scope.base_url == "https://api.openai.com/v1"
            && self.readers.iter().any(|row| {
                row.tenant == caller.tenant.as_str()
                    && row.person == caller.person.id().as_str()
                    && row.project == scope.parent_node_id
            })
    }
}

struct Caller {
    tenant: TenantAccount,
    person: SubjectPrincipal,
}

impl Caller {
    fn parse(metadata: RequestMetadata<'_>) -> Option<Self> {
        validate_published_subject(metadata.subject).ok()?;
        let parts: Vec<_> = metadata.subject.split('.').collect();
        let [tenant, "model_access", "v1", "person", id, SERVICE, METHOD] = parts[..] else {
            return None;
        };
        let reply = metadata.reply?;
        validate_published_subject(reply).ok()?;
        let inbox: Vec<_> = reply.split('.').collect();
        let ["_INBOX", account, "person", owner, _, _] = inbox[..] else {
            return None;
        };
        if account != tenant || owner != id {
            return None;
        }
        Some(Self {
            tenant: TenantAccount::parse(tenant).ok()?,
            person: SubjectPrincipal::from_tokens("person", id).ok()?,
        })
    }
}

struct Directory {
    inventory: ProviderCustodyInventory,
    access: PathBuf,
}

impl EndpointAdmission for Directory {
    fn admit(&self, metadata: RequestMetadata<'_>) -> Option<Box<dyn EndpointHandler + '_>> {
        Some(Box::new(Lookup {
            directory: self,
            caller: Caller::parse(metadata)?,
        }))
    }
}

struct Lookup<'a> {
    directory: &'a Directory,
    caller: Caller,
}

impl Lookup<'_> {
    async fn authorize(&self, request: &ListEligibleCredentialsRequest) -> Result<(), ServiceFault> {
        let policy = Policy::load(&self.directory.access).await.map_err(|_| unavailable())?;
        if !policy.allows(&self.caller, request) {
            return Err(fault(Code::PERMISSION_DENIED, "provider credential lookup denied"));
        }
        Ok(())
    }

    async fn list(&self, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let invalid = || ServiceFault::invalid_argument("invalid provider credential scope");
        if bytes.len() as u64 > MAX_CONTROL_RECORD_BYTES || encoding != ContentType::Protobuf {
            return Err(invalid());
        }
        let request: ListEligibleCredentialsRequest = encoding.decode(bytes).map_err(|_| invalid())?;
        if !(1..=256).contains(&request.parent_node_id.len())
            || !(1..=256).contains(&request.provider_id.len())
            || !(1..=2048).contains(&request.base_url.len())
        {
            return Err(invalid());
        }
        self.authorize(&request).await?;
        let secret_refs = self
            .directory
            .inventory
            .list_references(
                &self.caller.tenant,
                &request.parent_node_id,
                &request.provider_id,
                &request.base_url,
            )
            .await
            .map_err(|_| unavailable())?;
        self.authorize(&request).await?;
        encoding
            .encode(&ListEligibleCredentialsResponse { secret_refs })
            .map_err(|_| unavailable())
    }
}

impl EndpointHandler for Lookup<'_> {
    fn handle<'a>(
        &'a self,
        bytes: &'a [u8],
        encoding: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            tokio::time::timeout(NATS_TIMEOUT, self.list(bytes, encoding))
                .await
                .map_err(|_| unavailable())?
        })
    }
}

fn fault(code: Code, message: &str) -> ServiceFault {
    ServiceFault::new(Status {
        code: code.to_i32(),
        message: message.to_owned(),
        details: Vec::new(),
    })
    .unwrap_or_else(|_| ServiceFault::internal("provider directory failure"))
}

fn unavailable() -> ServiceFault {
    fault(Code::UNAVAILABLE, "provider credential directory unavailable")
}

pub(crate) async fn serve(
    client: &async_nats::Client,
    access: PathBuf,
) -> Result<async_nats::service::Service, DirectoryError> {
    Policy::load(&access).await?;
    let inventory = ProviderCustodyInventory::open(&async_nats::jetstream::new(client.clone()))
        .await
        .map_err(|_| DirectoryError::Inventory)?;
    let descriptor = ServiceDescriptor::new(
        ServiceName::from_input(&ServiceNameInput::new(SERVICE)).map_err(|_| DirectoryError::Endpoint)?,
        ServiceVersion::from_input(&ServiceVersionInput::new("0.1.0")).map_err(|_| DirectoryError::Endpoint)?,
    )
    .with_description("Lists eligible custody references for Provider Settings");
    let endpoint = NamedAdmittedEndpoint {
        method_name: MethodName::from_input(&MethodNameInput::new(METHOD)).map_err(|_| DirectoryError::Endpoint)?,
        metadata: DiscoveryMetadata::default(),
        subject: ServerSubjectPattern::new(&format!("*.model_access.v1.person.*.{SERVICE}.{METHOD}"))
            .map_err(|_| DirectoryError::Endpoint)?,
        admission: Box::new(Directory { inventory, access }),
    };
    let service = grpc_nats_micro::serve_named_admitted(
        client,
        &descriptor,
        ServiceOptions {
            content_type: WireType::CONTENT_TYPE_PROTOBUF.into(),
            ..Default::default()
        },
        vec![endpoint],
    )
    .await
    .map_err(|_| DirectoryError::Serve)?;
    client.flush().await.map_err(|_| DirectoryError::Serve)?;
    Ok(service)
}

pub(crate) async fn run(access: PathBuf) -> Result<(), DirectoryError> {
    let client = connect_operator(&NatsConfig::from_env(&SystemEnv))
        .await
        .map_err(|_| DirectoryError::Connection)?;
    let service = serve(&client, access).await?;
    trogon_std::signal::shutdown_signal().await;
    service.stop().await.map_err(|_| DirectoryError::Serve)
}

#[cfg(test)]
mod tests;
