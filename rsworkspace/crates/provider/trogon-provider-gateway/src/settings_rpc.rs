//! Common NATS admission for independently deployed Provider Settings services.
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use buffa::Enumeration as _;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointAdmission, EndpointHandler, MethodName, MethodNameInput,
    NamedAdmittedEndpoint, RequestMetadata, ServerSubjectPattern, ServiceDescriptor, ServiceFault, ServiceName,
    ServiceNameInput, ServiceVersion, ServiceVersionInput,
};
use serde::de::DeserializeOwned;
use tokio::io::AsyncReadExt;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::{NatsConfig, validate_published_subject};
use trogon_secrets_client::TenantAccount;
use trogon_std::env::SystemEnv;
use trogonai_proto::google::rpc::{Code, Status};
use trogonai_proto::nats::micro::v1alpha1::{ContentType as WireType, ServiceOptions};

use crate::constants::{MAX_CONTROL_RECORD_BYTES, NATS_TIMEOUT};
use crate::model_request::connect_operator;

const MAX_ACCESS_BYTES: u64 = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum SettingsError {
    #[error("settings service access policy unavailable or invalid")]
    Policy,
    #[error("settings service requires an authenticated TLS connection to NATS")]
    Connection,
    #[error("settings service could not open the protected inventory")]
    Inventory,
    #[error("settings service could not open protected connection history")]
    History,
    #[error("settings service endpoint is invalid")]
    Endpoint,
    #[error("settings service could not serve requests")]
    Serve,
}

pub(crate) async fn load_policy<T: DeserializeOwned>(path: &Path) -> Result<T, SettingsError> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|_| SettingsError::Policy)?
        .take(MAX_ACCESS_BYTES + 1);
    let mut text = String::new();
    if file
        .read_to_string(&mut text)
        .await
        .map_err(|_| SettingsError::Policy)?
        > MAX_ACCESS_BYTES as usize
    {
        return Err(SettingsError::Policy);
    }
    toml::from_str(&text).map_err(|_| SettingsError::Policy)
}

pub(crate) fn command_id(raw: &str) -> Option<trogon_decider_runtime::CommandId> {
    let id = raw.parse::<trogon_decider_runtime::CommandId>().ok()?;
    (!id.as_uuid().is_nil() && id.to_string() == raw).then_some(id)
}

pub(crate) struct Caller {
    pub(crate) tenant: TenantAccount,
    pub(crate) person: SubjectPrincipal,
}

impl Caller {
    pub(crate) fn parse(service: &str, method: &str, metadata: RequestMetadata<'_>) -> Option<Self> {
        validate_published_subject(metadata.subject).ok()?;
        let parts: Vec<_> = metadata.subject.split('.').collect();
        let [tenant, "model_access", "v1", "person", id, target, operation] = parts[..] else {
            return None;
        };
        if target != service || operation != method {
            return None;
        }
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

pub(crate) trait Operation: Send + Sync + 'static {
    const SERVICE: &'static str;
    const METHOD: &'static str;
    const DESCRIPTION: &'static str;
    const TIMEOUT: std::time::Duration = NATS_TIMEOUT;
    fn call(
        &self,
        caller: &Caller,
        bytes: &[u8],
        encoding: ContentType,
    ) -> impl Future<Output = Result<Vec<u8>, ServiceFault>> + Send;
}

struct Endpoint<R>(R);

impl<R: Operation> EndpointAdmission for Endpoint<R> {
    fn admit(&self, metadata: RequestMetadata<'_>) -> Option<Box<dyn EndpointHandler + '_>> {
        Some(Box::new(Invocation {
            operation: &self.0,
            caller: Caller::parse(R::SERVICE, R::METHOD, metadata)?,
        }))
    }
}

struct Invocation<'a, R> {
    operation: &'a R,
    caller: Caller,
}

impl<R: Operation> EndpointHandler for Invocation<'_, R> {
    fn handle<'a>(
        &'a self,
        bytes: &'a [u8],
        encoding: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            if bytes.len() as u64 > MAX_CONTROL_RECORD_BYTES || encoding != ContentType::Protobuf {
                return Err(ServiceFault::invalid_argument("invalid settings request"));
            }
            tokio::time::timeout(R::TIMEOUT, self.operation.call(&self.caller, bytes, encoding))
                .await
                .map_err(|_| unavailable())?
        })
    }
}

pub(crate) fn fault(code: Code, message: &str) -> ServiceFault {
    ServiceFault::new(Status {
        code: code.to_i32(),
        message: message.to_owned(),
        details: Vec::new(),
    })
    .unwrap_or_else(|_| ServiceFault::internal("provider settings failure"))
}

pub(crate) fn unavailable() -> ServiceFault {
    fault(Code::UNAVAILABLE, "provider settings unavailable")
}

pub(crate) async fn serve<R: Operation>(
    client: &async_nats::Client,
    operation: R,
) -> Result<async_nats::service::Service, SettingsError> {
    let service_name = R::SERVICE;
    let method = R::METHOD;
    let descriptor = ServiceDescriptor::new(
        ServiceName::from_input(&ServiceNameInput::new(service_name)).map_err(|_| SettingsError::Endpoint)?,
        ServiceVersion::from_input(&ServiceVersionInput::new("0.1.0")).map_err(|_| SettingsError::Endpoint)?,
    )
    .with_description(R::DESCRIPTION);
    let endpoint = NamedAdmittedEndpoint {
        method_name: MethodName::from_input(&MethodNameInput::new(method)).map_err(|_| SettingsError::Endpoint)?,
        metadata: DiscoveryMetadata::default(),
        subject: ServerSubjectPattern::new(&format!("*.model_access.v1.person.*.{service_name}.{method}"))
            .map_err(|_| SettingsError::Endpoint)?,
        admission: Box::new(Endpoint(operation)),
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
    .map_err(|_| SettingsError::Serve)?;
    client.flush().await.map_err(|_| SettingsError::Serve)?;
    Ok(service)
}

pub(crate) async fn run(
    access: PathBuf,
    start: impl AsyncFnOnce(&async_nats::Client, PathBuf) -> Result<async_nats::service::Service, SettingsError>,
) -> Result<(), SettingsError> {
    let client = connect_operator(&NatsConfig::from_env(&SystemEnv))
        .await
        .map_err(|_| SettingsError::Connection)?;
    let service = start(&client, access).await?;
    trogon_std::signal::shutdown_signal().await;
    service.stop().await.map_err(|_| SettingsError::Serve)
}
