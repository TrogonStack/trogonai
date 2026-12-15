//! The enrollment worker receives a project and an opaque plan reference only.
use std::{future::Future, path::PathBuf, pin::Pin, time::Duration};

use async_nats::jetstream::Context;
use buffa::Enumeration as _;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointAdmission, EndpointHandler, MethodName, MethodNameInput,
    NamedAdmittedEndpoint, RequestMetadata, ServerSubjectPattern, ServiceDescriptor, ServiceFault, ServiceName,
    ServiceNameInput, ServiceVersion, ServiceVersionInput,
};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::validate_published_subject;
use trogonai_proto::google::rpc::{Code, Status};
use trogonai_proto::model_access::provider_management::v1alpha1::{
    EnrollApprovedCredentialRequest as Request, EnrollApprovedCredentialResponse as Response,
};
use trogonai_proto::nats::micro::v1alpha1::{ContentType as WireType, ServiceOptions};

use super::{Error, History, approved};
use crate::{ServiceConfig, TenantAccount, constants::NATS_CONNECT_TIMEOUT};

const SERVICE: &str = "ProviderEnrollmentService";
const METHOD: &str = "EnrollApprovedCredential";

struct Writer {
    config: ServiceConfig,
    access: PathBuf,
    context: Context,
}

struct Caller {
    tenant: TenantAccount,
    person: SubjectPrincipal,
}

impl Caller {
    fn parse(metadata: RequestMetadata<'_>) -> Option<Self> {
        validate_published_subject(metadata.subject).ok()?;
        let parts: Vec<_> = metadata.subject.split('.').collect();
        let [tenant, "model_access", "v1", "person", person, SERVICE, METHOD] = parts[..] else {
            return None;
        };
        let reply = metadata.reply?;
        validate_published_subject(reply).ok()?;
        let inbox: Vec<_> = reply.split('.').collect();
        let ["_INBOX", account, "person", owner, _, _] = inbox[..] else {
            return None;
        };
        if account != tenant || owner != person {
            return None;
        }
        Some(Self {
            tenant: TenantAccount::parse(tenant).ok()?,
            person: SubjectPrincipal::from_tokens("person", person).ok()?,
        })
    }
}

struct Enrollment<'a> {
    writer: &'a Writer,
    caller: Caller,
}

impl EndpointAdmission for Writer {
    fn admit(&self, metadata: RequestMetadata<'_>) -> Option<Box<dyn EndpointHandler + '_>> {
        Some(Box::new(Enrollment {
            writer: self,
            caller: Caller::parse(metadata)?,
        }))
    }
}

fn fault(error: Error) -> ServiceFault {
    let (code, message) = match error {
        Error::Denied => (Code::PERMISSION_DENIED, "enrollment denied"),
        Error::Inactive | Error::Occupied => (Code::FAILED_PRECONDITION, "enrollment requires custodian review"),
        _ => (Code::UNAVAILABLE, "enrollment unconfirmed"),
    };
    ServiceFault::new(Status {
        code: code.to_i32(),
        message: message.to_owned(),
        details: Vec::new(),
    })
    .unwrap_or_else(|_| ServiceFault::internal("enrollment unavailable"))
}

fn parse(bytes: &[u8], encoding: ContentType) -> Result<Request, ServiceFault> {
    let invalid = || ServiceFault::invalid_argument("invalid enrollment request");
    if bytes.len() > 4096 || encoding != ContentType::Protobuf {
        return Err(invalid());
    }
    let request: Request = encoding.decode(bytes).map_err(|_| invalid())?;
    if !(1..=256).contains(&request.parent_node_id.len())
        || request.secret_ref.len() != 43
        || !request
            .secret_ref
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(invalid());
    }
    Ok(request)
}

impl EndpointHandler for Enrollment<'_> {
    fn handle<'a>(
        &'a self,
        bytes: &'a [u8],
        encoding: ContentType,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, ServiceFault>> + Send + 'a>> {
        Box::pin(async move {
            let request = parse(bytes, encoding)?;
            let result = approved::enroll(
                &self.writer.config,
                &self.writer.access,
                &self.writer.context,
                &self.caller.tenant,
                self.caller.person.id().as_str(),
                &request.parent_node_id,
                &request.secret_ref,
            );
            tokio::time::timeout(Duration::from_secs(30), result)
                .await
                .map_err(|_| fault(Error::Unconfirmed))?
                .map_err(fault)?;
            encoding
                .encode(&Response {
                    secret_ref: request.secret_ref,
                })
                .map_err(|_| fault(Error::Unconfirmed))
        })
    }
}

pub(super) async fn run(config: ServiceConfig, access: PathBuf) -> Result<(), Error> {
    approved::validate_access(&access)?;
    let client = trogon_nats::connect_once(&config.nats, config.nats.auth.clone(), NATS_CONNECT_TIMEOUT)
        .await
        .map_err(|_| Error::History)?;
    let service = start(&client, config, access).await?;
    trogon_std::signal::shutdown_signal().await;
    service.stop().await.map_err(|_| Error::History)
}

pub(super) async fn start(
    client: &async_nats::Client,
    config: ServiceConfig,
    access: PathBuf,
) -> Result<async_nats::service::Service, Error> {
    let context = async_nats::jetstream::new(client.clone());
    History::open(context.clone(), config.credential_stream.as_str()).await?;
    super::inventory::open(&context).await?;
    let descriptor = ServiceDescriptor::new(
        ServiceName::from_input(&ServiceNameInput::new(SERVICE)).map_err(|_| Error::Configuration)?,
        ServiceVersion::from_input(&ServiceVersionInput::new("0.1.0")).map_err(|_| Error::Configuration)?,
    )
    .with_description("Enrolls approved custody references for Provider Settings");
    let endpoint = NamedAdmittedEndpoint {
        method_name: MethodName::from_input(&MethodNameInput::new(METHOD)).map_err(|_| Error::Configuration)?,
        metadata: DiscoveryMetadata::default(),
        subject: ServerSubjectPattern::new(&format!("*.model_access.v1.person.*.{SERVICE}.{METHOD}"))
            .map_err(|_| Error::Configuration)?,
        admission: Box::new(Writer {
            config,
            access,
            context,
        }),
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
    .map_err(|_| Error::History)?;
    client.flush().await.map_err(|_| Error::History)?;
    Ok(service)
}

#[cfg(test)]
mod tests;
