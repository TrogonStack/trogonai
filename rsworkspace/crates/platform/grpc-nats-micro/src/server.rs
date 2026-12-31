//! Registers a [`ServiceBinding`] as a NATS micro service (ADR 0016 §1, §5):
//! discovery, versioning, and per-endpoint stats come from `async_nats`'s
//! `service` feature. Only the error reply path (§3) bypasses micro's own
//! `respond`, because micro's error helper cannot carry a status body.
//!
//! [`answer`] is the same negotiation and reply encoding for a service that
//! takes its requests from a subscription of its own instead of a micro
//! registration.

use std::sync::Arc;

use async_nats::service::{Service, ServiceExt as _, endpoint::Endpoint};
use async_nats::{Client, HeaderMap};
use futures_util::StreamExt as _;
use thiserror::Error;
use trogon_nats::PublishClient;
use trogonai_base_proto::trogon::nats::micro::v1alpha1::ServiceOptions;

use crate::binding::{ServiceBinding, ServiceDescriptor};
use crate::constants::HEADER_CONTENT_TYPE;
use crate::content_type::{ContentType, EncodeError};
use crate::content_type_input::ContentTypeInput;
use crate::discovery_metadata::DiscoveryMetadata;
use crate::method_name::MethodName;
use crate::service_fault::ServiceFault;
use crate::status_codec::{self, EncodedReply, Outcome};

pub use crate::endpoint_handler::EndpointHandler;

#[derive(Debug, Error)]
pub enum ServeError {
    #[error("binding declares {methods} RPC methods but {handlers} handlers were supplied")]
    HandlerCount { methods: usize, handlers: usize },
    #[error("failed to start NATS micro service: {0}")]
    Start(#[source] async_nats::Error),
    #[error("failed to register endpoint {subject}: {source}")]
    Endpoint {
        subject: String,
        #[source]
        source: async_nats::Error,
    },
}

/// Register every distinct subject for each RPC with the same handler.
/// Supply one handler per [`ServiceBinding::methods`] entry, in declaration order.
pub async fn serve(
    client: &Client,
    binding: &ServiceBinding,
    handlers: Vec<Box<dyn EndpointHandler>>,
) -> Result<async_nats::service::Service, ServeError> {
    check_handler_count(binding, handlers.len())?;
    let (service, methods) = register(client, binding).await?;
    let policy = Arc::new(binding.policy().clone());
    for (method, handler) in methods.into_iter().zip(handlers) {
        let handler: Arc<dyn EndpointHandler> = handler.into();
        for mut endpoint in method.endpoints {
            let client = client.clone();
            let policy = policy.clone();
            let handler = handler.clone();
            tokio::spawn(async move {
                while let Some(request) = endpoint.next().await {
                    dispatch(&client, &request, &policy, handler.as_ref()).await;
                }
            });
        }
    }
    Ok(service)
}

/// The subscriptions for one RPC, grouped so a custom dispatcher can share
/// its handler and concurrency limit across all of the method's subjects.
pub struct MethodEndpoints {
    pub name: MethodName,
    pub endpoints: Vec<Endpoint>,
}

/// Register a binding for a dispatcher that needs the original request, for
/// example to stream multiple replies. Poll the returned endpoints and use
/// [`answer`] with [`ServiceBinding::policy`] for negotiation and error encoding.
pub async fn register(
    client: &Client,
    binding: &ServiceBinding,
) -> Result<(Service, Vec<MethodEndpoints>), ServeError> {
    let pending = PendingRegistration::start(client, binding.descriptor()).await?;
    let mut methods = Vec::with_capacity(binding.methods().len());
    for method in binding.methods() {
        let mut endpoints = Vec::with_capacity(method.subjects().len());
        for (index, subject) in method.subjects().iter().enumerate() {
            // async-nats keys discovery and statistics by name. A hyphen
            // cannot occur in a protobuf method name.
            let name = if method.subjects().len() == 1 {
                method.method_name().to_string()
            } else {
                format!("{}-{}", method.method_name(), index + 1)
            };
            endpoints.push(pending.add(name, subject.to_string(), method.metadata()).await?);
        }
        methods.push(MethodEndpoints {
            name: method.method_name().clone(),
            endpoints,
        });
    }
    Ok((pending.finish(), methods))
}

fn check_handler_count(binding: &ServiceBinding, handlers: usize) -> Result<(), ServeError> {
    let methods = binding.methods().len();
    if methods != handlers {
        return Err(ServeError::HandlerCount { methods, handlers });
    }
    Ok(())
}

pub struct AdmittedEndpoint {
    pub subject: crate::ServerSubjectPattern,
    pub admission: Box<dyn crate::EndpointAdmission>,
}

pub struct NamedAdmittedEndpoint {
    pub method_name: MethodName,
    pub metadata: DiscoveryMetadata,
    pub subject: crate::ServerSubjectPattern,
    pub admission: Box<dyn crate::EndpointAdmission>,
}

/// Register an explicit admission pattern per method in place of the concrete
/// routes. Every request passes through the supplied admission policy.
pub async fn serve_admitted(
    client: &Client,
    binding: &ServiceBinding,
    content_type_policy: ServiceOptions,
    endpoints: Vec<AdmittedEndpoint>,
) -> Result<async_nats::service::Service, ServeError> {
    check_handler_count(binding, endpoints.len())?;
    let named = binding
        .methods()
        .iter()
        .zip(endpoints)
        .map(|(method, endpoint)| NamedAdmittedEndpoint {
            method_name: method.method_name().clone(),
            metadata: method.metadata().clone(),
            subject: endpoint.subject,
            admission: endpoint.admission,
        })
        .collect();
    serve_named_admitted(client, binding.descriptor(), content_type_policy, named).await
}

/// Register named admitted endpoints on their validated subscription patterns.
/// Each entry owns its method metadata and admission, so no unused concrete address is derived.
pub async fn serve_named_admitted(
    client: &Client,
    descriptor: &ServiceDescriptor,
    content_type_policy: ServiceOptions,
    endpoints: Vec<NamedAdmittedEndpoint>,
) -> Result<async_nats::service::Service, ServeError> {
    let pending = PendingRegistration::start(client, descriptor).await?;
    let policy = Arc::new(content_type_policy);
    for endpoint in endpoints {
        let mut subscription = pending
            .add(
                endpoint.method_name.to_string(),
                endpoint.subject.as_str().to_owned(),
                &endpoint.metadata,
            )
            .await?;
        let client = client.clone();
        let policy = policy.clone();
        tokio::spawn(async move {
            while let Some(request) = subscription.next().await {
                if let Some(admitted) = admit_request(&request.message, endpoint.admission.as_ref()) {
                    dispatch(&client, &request, &policy, admitted.handler.as_ref()).await;
                }
            }
        });
    }
    Ok(pending.finish())
}

// Dropping async-nats' handle detaches its discovery task. Retire that
// responder if registration fails or the caller cancels during endpoint setup.
struct PendingRegistration(Option<async_nats::service::Service>);

impl Drop for PendingRegistration {
    fn drop(&mut self) {
        if let Some(service) = self.0.take() {
            tokio::spawn(service.stop());
        }
    }
}

impl PendingRegistration {
    async fn start(client: &Client, descriptor: &ServiceDescriptor) -> Result<Self, ServeError> {
        let mut builder = client.service_builder();
        if let Some(description) = descriptor.description() {
            builder = builder.description(description);
        }
        if !descriptor.metadata().is_empty() {
            builder = builder.metadata(descriptor.metadata().entries().clone());
        }
        let service = builder
            .start(descriptor.name().as_str(), descriptor.version().as_str())
            .await
            .map_err(ServeError::Start)?;
        Ok(Self(Some(service)))
    }

    async fn add(&self, name: String, subject: String, metadata: &DiscoveryMetadata) -> Result<Endpoint, ServeError> {
        let Some(service) = self.0.as_ref() else {
            unreachable!("new registration owns the service");
        };
        let mut builder = service.endpoint_builder().name(name);
        if !metadata.is_empty() {
            builder = builder.metadata(metadata.entries().clone());
        }
        builder
            .add(subject.clone())
            .await
            .map_err(|source| ServeError::Endpoint { subject, source })
    }

    fn finish(mut self) -> Service {
        let Some(registered) = self.0.take() else {
            unreachable!("registration owns the service until handoff");
        };
        registered
    }
}

/// Admission is the only path to negotiation, execution and either reply channel.
pub async fn dispatch_admitted<P: PublishClient>(
    client: &P,
    message: &async_nats::Message,
    policy: &ServiceOptions,
    admission: &dyn crate::EndpointAdmission,
) {
    let Some(AdmittedRequest { handler, reply }) = admit_request(message, admission) else {
        return;
    };
    let (content_type, outcome) = resolve(message.headers.as_ref(), &message.payload, policy, handler.as_ref()).await;
    match outcome {
        Ok(body) => {
            let mut headers = HeaderMap::new();
            headers.insert(HEADER_CONTENT_TYPE, content_type.header_value());
            let published = client.publish_with_headers(reply, headers, body.into()).await;
            warn_if_undelivered(published, ReplyKind::Success);
        }
        Err(fault) => {
            let published = reply_error(client, Some(reply), fault, content_type).await;
            let _ = published.inspect_err(warn_unencodable);
        }
    }
}

struct AdmittedRequest<'a> {
    handler: Box<dyn EndpointHandler + 'a>,
    reply: async_nats::Subject,
}

fn admit_request<'a>(
    message: &async_nats::Message,
    admission: &'a dyn crate::EndpointAdmission,
) -> Option<AdmittedRequest<'a>> {
    let reply = message.reply.clone()?;
    let handler = admission.admit(crate::RequestMetadata {
        subject: message.subject.as_str(),
        reply: Some(reply.as_str()),
    })?;
    Some(AdmittedRequest { handler, reply })
}

async fn dispatch<P: PublishClient>(
    client: &P,
    request: &async_nats::service::Request,
    content_type_policy: &ServiceOptions,
    handler: &dyn EndpointHandler,
) {
    let (content_type, outcome) = resolve(
        request.message.headers.as_ref(),
        &request.message.payload,
        content_type_policy,
        handler,
    )
    .await;

    match outcome {
        Ok(body) => reply_success(request, body, content_type).await,
        Err(fault) => {
            let reply = request.message.reply.clone();
            let published = reply_error(client, reply, fault, content_type).await;
            let _ = published.inspect_err(warn_unencodable);
        }
    }
}

/// Answer one request the way an endpoint [`serve`] registers would: negotiate
/// its encoding against `content_type_policy` (ADR 0016 §4), run `handler`,
/// and encode the outcome as the reply ADR 0016 §3 defines, `Content-Type`
/// included.
///
/// This is for a service whose subject micro cannot register, such as one
/// with wildcards at the positions that name its caller, so it subscribes on
/// its own and publishes the returned reply to the request's reply subject.
/// Micro's discovery and endpoint statistics do not cover such a service.
///
/// # Errors
///
/// Returns [`EncodeError`] when the outcome is an error whose `Status` will not
/// encode, which leaves no reply to send.
pub async fn answer(
    headers: Option<&HeaderMap>,
    payload: &[u8],
    content_type_policy: &ServiceOptions,
    handler: &dyn EndpointHandler,
) -> Result<EncodedReply, EncodeError> {
    let (content_type, outcome) = resolve(headers, payload, content_type_policy, handler).await;
    let outcome = match outcome {
        Ok(body) => Outcome::Success(bytes::Bytes::from(body)),
        Err(fault) => Outcome::Error(fault),
    };
    let mut reply = status_codec::encode_reply(outcome, content_type)?;
    reply.headers.insert(HEADER_CONTENT_TYPE, content_type.header_value());
    Ok(reply)
}

/// Negotiate the request's encoding (ADR 0016 §4), run the handler, and report
/// the encoding the reply must use either way.
///
/// A caller the policy turns away still has to be able to read why, so the
/// rejection is reported in the encoding the caller asked for; an encoding this
/// binding does not speak leaves protobuf as the only choice.
async fn resolve(
    headers: Option<&HeaderMap>,
    payload: &[u8],
    content_type_policy: &ServiceOptions,
    handler: &dyn EndpointHandler,
) -> (ContentType, Result<Vec<u8>, ServiceFault>) {
    let requested = headers
        .and_then(|headers| headers.get(HEADER_CONTENT_TYPE))
        .map(|value| ContentTypeInput::new(value.as_str()));

    match ContentType::negotiate(content_type_policy, requested.as_ref()) {
        Ok(content_type) => {
            let outcome = handler.handle(payload, content_type).await;
            (content_type, outcome)
        }
        Err(_error) => {
            let rejection_content_type = requested
                .as_ref()
                .and_then(ContentType::from_input)
                .unwrap_or(ContentType::Protobuf);
            (
                rejection_content_type,
                Err(ServiceFault::invalid_argument("unsupported request encoding")),
            )
        }
    }
}

async fn reply_success(request: &async_nats::service::Request, body: Vec<u8>, content_type: ContentType) {
    let mut headers = HeaderMap::new();
    headers.insert(HEADER_CONTENT_TYPE, content_type.header_value());
    let published = request
        .respond_with_headers(Ok(bytes::Bytes::from(body)), headers)
        .await;
    warn_if_undelivered(published, ReplyKind::Success);
}

/// Publish an error reply directly on the client, bypassing
/// [`async_nats::service::Request::respond_with_headers`].
///
/// `respond_with_headers` always publishes an empty body on `Err(..)`
/// (`async-nats` 0.49.1 `service/mod.rs`), which cannot satisfy ADR 0016 §3:
/// the error reply body must be one complete `google.rpc.Status`. Publishing
/// directly is the only way to set both the error headers and a non-empty
/// body. The trade-off is that this bypasses micro's own `num_errors` /
/// `last_error` endpoint statistics bookkeeping, which only `respond`/
/// `respond_with_headers` update; ADR 0016 treats stats-counting as a
/// convenience micro provides, not an invariant, so body-completeness wins.
async fn reply_error<P: PublishClient>(
    client: &P,
    reply: Option<async_nats::Subject>,
    fault: ServiceFault,
    content_type: ContentType,
) -> Result<(), EncodeError> {
    let Some(reply) = reply else {
        tracing::warn!("grpc-nats-micro: request had no reply subject; dropping error reply");
        return Ok(());
    };
    let encoded = status_codec::encode_reply(Outcome::Error(fault), content_type)?;
    let mut headers = encoded.headers;
    headers.insert(HEADER_CONTENT_TYPE, content_type.header_value());
    let published = client.publish_with_headers(reply, headers, encoded.body).await;
    warn_if_undelivered(published, ReplyKind::Error);
    Ok(())
}

/// A `Status` that will not encode leaves nothing to report: ADR 0016 §3 makes
/// the error body one complete `Status`, and half of one is not that.
fn warn_unencodable(error: &EncodeError) {
    tracing::warn!(error = %error, "grpc-nats-micro: failed to encode error reply");
}

/// Which half of the reply contract a failed publish belongs to, so the log
/// line says what was lost without a second message per call site.
enum ReplyKind {
    Success,
    Error,
}

impl ReplyKind {
    const fn as_str(&self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Error => "error",
        }
    }
}

/// A reply that cannot be delivered has nowhere left to go: micro offers no
/// redelivery channel, and the caller learns of it by timing out.
fn warn_if_undelivered<E>(published: Result<(), E>, reply_kind: ReplyKind)
where
    E: std::fmt::Display,
{
    if let Err(error) = published {
        let reply_kind = reply_kind.as_str();
        tracing::warn!(error = %error, reply_kind, "grpc-nats-micro: failed to publish reply");
    }
}

#[cfg(test)]
mod tests;
