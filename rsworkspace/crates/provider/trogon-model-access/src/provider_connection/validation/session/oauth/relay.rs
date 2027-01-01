//! Signs one finite or streaming model request for the trusted Session relay.
//! The HTTP_PROXY grant selects the destination and the credential in custody.

mod constants;
mod response;
mod transport;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use tokio::time::Instant;
use trogon_connector_relay::SignedRelayRequest;
use trogon_connector_relay::{RelayConfirmationKey, RelayFetch, RelayFetchClient, RelayFetchResponse, RelayTransport};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionGrantRef, InvocationId, ProxyBindingId,
};
use trogonai_harness_contracts::provider::EventStream;
use trogonai_harness_host::http::ResponseBody;
use trogonai_harness_types::ProviderCompletion;

use super::super::{
    NativeReply, NativeRequest,
    constants::{ANTHROPIC_VERSION, MAX_LIFETIME},
    invocation::PrimaryInvocation,
};
use super::PersonalProtocol;
use crate::provider_connection::constants::MAX_TURN_PROMPT_BYTES;
use transport::OneShotHttps;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RelayError {
    #[error("invalid model relay configuration")]
    Configuration,
    #[error("invalid model relay request")]
    Request,
    #[error("model relay grant expired")]
    Expired,
    #[error("model relay dispatch outcome is unknown")]
    OutcomeUnknown,
    #[error("unconfirmed model relay response")]
    Response,
}

pub(in crate::provider_connection::validation::session) enum OAuthReply {
    Complete(Box<ProviderCompletion>),
    Streaming(EventStream),
}

enum Operation {
    Generate {
        protocol: PersonalProtocol,
        streaming: bool,
    },
    CountTokens,
}

pub(in crate::provider_connection::validation::session) trait StreamTransport:
    RelayTransport + Clone
{
    fn open_stream(&self, request: SignedRelayRequest)
    -> impl Future<Output = Result<ResponseBody, RelayError>> + Send;

    fn open_responses(
        &self,
        request: SignedRelayRequest,
    ) -> impl Future<Output = Result<NativeReply, RelayError>> + Send {
        async move { self.open_stream(request).await.map(NativeReply::Stream) }
    }
}

struct Client<T> {
    signer: RelayFetchClient<T>,
    transport: T,
}

#[async_trait]
trait Fetch: Send + Sync {
    async fn fetch_once(&self, request: RelayFetch) -> Result<RelayFetchResponse, RelayError>;
    async fn stream_once(&self, request: RelayFetch) -> Result<ResponseBody, RelayError>;
    async fn responses_once(&self, request: RelayFetch) -> Result<NativeReply, RelayError>;
}

#[async_trait]
impl<T: StreamTransport> Fetch for Client<T> {
    async fn fetch_once(&self, request: RelayFetch) -> Result<RelayFetchResponse, RelayError> {
        self.signer.fetch(request).await.map_err(|_| RelayError::OutcomeUnknown)
    }

    async fn stream_once(&self, request: RelayFetch) -> Result<ResponseBody, RelayError> {
        let signed = self.signer.sign(&request).map_err(|_| RelayError::Request)?;
        self.transport.open_stream(signed).await
    }

    async fn responses_once(&self, request: RelayFetch) -> Result<NativeReply, RelayError> {
        let signed = self.signer.sign(&request).map_err(|_| RelayError::Request)?;
        self.transport.open_responses(signed).await
    }
}

/// Constructed by the trusted Session host from one pinned HTTP proxy grant.
#[derive(Clone)]
pub struct OAuthRelay {
    client: Arc<dyn Fetch>,
    origin: String,
    grant_ref: ConnectionGrantRef,
    binding_id: ProxyBindingId,
    key_id: String,
    expires_at: SystemTime,
}

impl OAuthRelay {
    pub fn new(
        origin: String,
        key: RelayConfirmationKey,
        grant_ref: ConnectionGrantRef,
        binding_id: ProxyBindingId,
        expires_at: SystemTime,
    ) -> Result<Self, RelayError> {
        Self::build(origin, key, grant_ref, binding_id, expires_at, OneShotHttps::new()?)
    }

    pub(super) fn with_root(
        origin: String,
        key: RelayConfirmationKey,
        grant_ref: ConnectionGrantRef,
        binding_id: ProxyBindingId,
        expires_at: SystemTime,
        pem: Option<&str>,
    ) -> Result<Self, RelayError> {
        Self::build(
            origin,
            key,
            grant_ref,
            binding_id,
            expires_at,
            OneShotHttps::with_root(pem)?,
        )
    }

    #[cfg(test)]
    pub(in crate::provider_connection::validation::session) fn with_transport(
        origin: String,
        key: RelayConfirmationKey,
        grant_ref: ConnectionGrantRef,
        binding_id: ProxyBindingId,
        expires_at: SystemTime,
        transport: impl StreamTransport + 'static,
    ) -> Result<Self, RelayError> {
        Self::build(origin, key, grant_ref, binding_id, expires_at, transport)
    }

    fn build(
        origin: String,
        key: RelayConfirmationKey,
        grant_ref: ConnectionGrantRef,
        binding_id: ProxyBindingId,
        expires_at: SystemTime,
        transport: impl StreamTransport + 'static,
    ) -> Result<Self, RelayError> {
        if grant_ref.grant_id.as_option().is_none_or(|id| id.value.is_empty())
            || grant_ref
                .resource_parent
                .as_option()
                .and_then(|p| p.project_id.as_option())
                .is_none_or(|id| id.value.is_empty())
            || !(1..=128).contains(&binding_id.value.len())
            || !binding_id
                .value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || !url::Url::parse(&origin).is_ok_and(|url| url.origin().ascii_serialization() == origin)
        {
            return Err(RelayError::Configuration);
        }
        proof_window(SystemTime::now(), expires_at)?;
        let key_id = key.key_id().to_owned();
        let signer =
            RelayFetchClient::new(origin.clone(), key, transport.clone()).map_err(|_| RelayError::Configuration)?;
        Ok(Self {
            client: Arc::new(Client { signer, transport }),
            origin,
            grant_ref,
            binding_id,
            key_id,
            expires_at,
        })
    }

    pub(super) fn origin(&self) -> &str {
        &self.origin
    }

    pub(super) fn grant_ref(&self) -> &ConnectionGrantRef {
        &self.grant_ref
    }

    pub(super) fn binding_id(&self) -> &ProxyBindingId {
        &self.binding_id
    }

    pub(super) fn key_id(&self) -> &str {
        &self.key_id
    }

    pub(super) fn renewed(&self, expires_at: SystemTime) -> Result<Self, RelayError> {
        proof_window(SystemTime::now(), expires_at)?;
        Ok(Self {
            expires_at,
            ..self.clone()
        })
    }

    pub(super) fn expires_at(&self) -> SystemTime {
        self.expires_at
    }

    #[cfg(test)]
    async fn complete(
        &self,
        invocation: &PrimaryInvocation<'_>,
        model: &str,
        protocol: PersonalProtocol,
    ) -> Result<ProviderCompletion, RelayError> {
        match self.dispatch(invocation, model, protocol, false).await? {
            OAuthReply::Complete(done) => Ok(*done),
            OAuthReply::Streaming(_) => Err(RelayError::Response),
        }
    }

    pub(in crate::provider_connection::validation::session) async fn dispatch(
        &self,
        invocation: &PrimaryInvocation<'_>,
        model: &str,
        protocol: PersonalProtocol,
        streaming: bool,
    ) -> Result<OAuthReply, RelayError> {
        invocation.check_size().map_err(|_| RelayError::Request)?;
        invocation
            .check_oauth(model, protocol, streaming)
            .map_err(|_| RelayError::Request)?;
        let (request, deadline) = self.request(
            invocation.id,
            invocation.body.to_vec(),
            Operation::Generate { protocol, streaming },
        )?;
        if streaming {
            let body = tokio::time::timeout_at(deadline, self.client.stream_once(request))
                .await
                .map_err(|_| RelayError::OutcomeUnknown)??;
            let events = match protocol {
                PersonalProtocol::Responses => trogonai_harness_gateway::primary_relay_text_stream(body, model),
                PersonalProtocol::Messages => crate::provider_connection::messages::stream::events(body, model),
            };
            return Ok(OAuthReply::Streaming(transport::until_expiry(
                events,
                deadline,
                self.expires_at,
            )));
        }
        let reply = self.finite(request, deadline).await?;
        response::assistant_text(reply, model, protocol).map(|done| OAuthReply::Complete(Box::new(done)))
    }

    pub(in crate::provider_connection::validation::session) async fn count_tokens(
        &self,
        id: uuid::Uuid,
        model: &str,
        prompt: &str,
    ) -> Result<u64, RelayError> {
        if id.is_nil()
            || !PersonalProtocol::Messages.valid_model(model)
            || prompt.len() > MAX_TURN_PROMPT_BYTES
            || prompt.trim().is_empty()
        {
            return Err(RelayError::Request);
        }
        let body =
            crate::provider_connection::messages::encode_count(model, prompt).map_err(|_| RelayError::Request)?;
        let (request, deadline) = self.request(id, body, Operation::CountTokens)?;
        response::input_tokens(self.finite(request, deadline).await?)
    }

    pub(in crate::provider_connection::validation::session) async fn native(
        &self,
        id: uuid::Uuid,
        request: NativeRequest,
    ) -> Result<NativeReply, RelayError> {
        if id.is_nil()
            || !request.protocol.valid_native_model(&request.model)
            || (request.protocol == PersonalProtocol::Responses
                && (!request.stream || request.count || request.beta_query || request.beta.is_some()))
            || request.body.is_empty()
            || request.body.len() > trogon_connector_relay::TransportLimits::platform().max_request_content
            || (request.count && request.stream)
        {
            return Err(RelayError::Request);
        }
        let operation = if request.count {
            Operation::CountTokens
        } else {
            Operation::Generate {
                protocol: request.protocol,
                streaming: request.stream,
            }
        };
        let (mut fetch, deadline) = self.request(id, request.body, operation)?;
        if request.beta_query {
            fetch.path_and_query.push_str("?beta=true");
        }
        if let Some(beta) = request.beta {
            fetch.headers.push(("anthropic-beta".into(), beta));
        }
        if !request.stream {
            let reply = self.finite(fetch, deadline).await?;
            return response::native_json(reply).map(NativeReply::json);
        }
        let reply = tokio::time::timeout_at(deadline, async {
            if request.protocol == PersonalProtocol::Responses {
                return self.client.responses_once(fetch).await;
            }
            self.client.stream_once(fetch).await.map(NativeReply::Stream)
        })
        .await
        .map_err(|_| RelayError::OutcomeUnknown)??;
        if Instant::now() >= deadline || SystemTime::now() >= self.expires_at {
            return Err(RelayError::OutcomeUnknown);
        }
        let NativeReply::Stream(body) = reply else {
            return Ok(reply);
        };
        Ok(NativeReply::Stream(transport::native_stream(
            body,
            deadline,
            self.expires_at,
        )))
    }

    fn request(
        &self,
        id: uuid::Uuid,
        body: Vec<u8>,
        operation: Operation,
    ) -> Result<(RelayFetch, Instant), RelayError> {
        let (protocol, path, streaming) = match operation {
            Operation::Generate { protocol, streaming } => (protocol, protocol.path(), streaming),
            Operation::CountTokens => (PersonalProtocol::Messages, "/v1/messages/count_tokens", false),
        };
        let now = SystemTime::now();
        let (created_at, expires_at) = proof_window(now, self.expires_at)?;
        let remaining = self.expires_at.duration_since(now).map_err(|_| RelayError::Expired)?;
        let deadline = Instant::now() + remaining.min(MAX_LIFETIME);
        let media = if streaming {
            "text/event-stream"
        } else {
            "application/json"
        };
        let mut headers = vec![("accept".to_owned(), media.to_owned())];
        if protocol == PersonalProtocol::Messages {
            headers.push(("anthropic-version".to_owned(), ANTHROPIC_VERSION.to_owned()));
        }
        let request = RelayFetch {
            grant_ref: self.grant_ref.clone(),
            binding_id: self.binding_id.clone(),
            invocation_id: InvocationId { value: id.to_string() },
            method: "POST".to_owned(),
            path_and_query: path.to_owned(),
            content_type: "application/json".to_owned(),
            headers,
            body,
            created_at,
            expires_at,
            file_import_id: None,
            provider_account: None,
        };
        Ok((request, deadline))
    }

    async fn finite(&self, request: RelayFetch, deadline: Instant) -> Result<RelayFetchResponse, RelayError> {
        let reply = tokio::time::timeout_at(deadline, self.client.fetch_once(request))
            .await
            .map_err(|_| RelayError::OutcomeUnknown)??;
        if Instant::now() >= deadline || SystemTime::now() >= self.expires_at {
            return Err(RelayError::OutcomeUnknown);
        }
        Ok(reply)
    }
}

fn proof_window(now: SystemTime, expiry: SystemTime) -> Result<(i64, i64), RelayError> {
    let seconds = |time: SystemTime| {
        time.duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .ok_or(RelayError::Expired)
    };
    let created = seconds(now)?;
    let expires = seconds(expiry)?.min(created.saturating_add(MAX_LIFETIME.as_secs() as i64));
    if created >= expires {
        return Err(RelayError::Expired);
    }
    Ok((created, expires))
}
