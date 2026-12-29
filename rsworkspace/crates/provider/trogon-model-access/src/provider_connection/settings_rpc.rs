//! Common NATS admission for independently deployed Provider Settings services.
use std::future::Future;
use std::pin::Pin;

use buffa::Enumeration as _;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointAdmission, EndpointHandler, MethodName, MethodNameInput,
    NamedAdmittedEndpoint, RequestMetadata, ServerSubjectPattern, ServiceDescriptor, ServiceFault, ServiceName,
    ServiceNameInput, ServiceVersion, ServiceVersionInput,
};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::validate_published_subject;
use trogon_secrets_client::TenantAccount;
use trogonai_proto::google::rpc::{Code, Status};
use trogonai_proto::nats::micro::v1alpha1::{ContentType as WireType, ServiceOptions};

pub use super::constants::{MAX_CONTROL_RECORD_BYTES, NATS_TIMEOUT};

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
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

pub fn command_id(raw: &str) -> Option<trogon_decider_runtime::CommandId> {
    let id = raw.parse::<trogon_decider_runtime::CommandId>().ok()?;
    (!id.as_uuid().is_nil() && id.to_string() == raw).then_some(id)
}

pub struct Caller {
    pub tenant: TenantAccount,
    pub person: SubjectPrincipal,
}

impl Caller {
    pub fn parse(service: &str, method: &str, metadata: RequestMetadata<'_>) -> Option<Self> {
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

pub trait Operation: Send + Sync + 'static {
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

/// Dispatch for an already admitted in-process owner with the same wire limits
/// and timeout as the broker endpoint.
#[cfg(any(test, feature = "team-sessions"))]
pub(super) async fn invoke_owned<R: Operation>(
    operation: R,
    caller: Caller,
    bytes: Vec<u8>,
) -> Result<Vec<u8>, ServiceFault> {
    Invocation {
        operation: &operation,
        caller,
    }
    .handle(&bytes, ContentType::Protobuf)
    .await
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

pub fn fault(code: Code, message: &str) -> ServiceFault {
    ServiceFault::new(Status {
        code: code.to_i32(),
        message: message.to_owned(),
        details: Vec::new(),
    })
    .unwrap_or_else(|_| ServiceFault::internal("provider settings failure"))
}

pub fn unavailable() -> ServiceFault {
    fault(Code::UNAVAILABLE, "provider settings unavailable")
}

pub async fn serve<R: Operation>(
    client: &async_nats::Client,
    operation: R,
) -> Result<async_nats::service::Service, SettingsError> {
    serve_on(client, operation, "*.model_access.v1.person.*").await
}

pub(super) async fn serve_on<R: Operation>(
    client: &async_nats::Client,
    operation: R,
    prefix: &str,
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
        subject: ServerSubjectPattern::new(&format!("{prefix}.{service_name}.{method}"))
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
