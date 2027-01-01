//! Protected custody code exchange.
//!
//! The connections service sends `ExchangeAuthorizationCode` on the protected
//! `{tenant}.secrets.v1.service.{caller}.SecretExchangeService` route. The
//! caller's NATS credentials and the secrets service's registered
//! connections-service admission are the authorization boundary; the payload
//! carries no authority. The code and state are sealed to the secrets service
//! xkey by the registered connections-service xkey.

use exchange_v1::__buffa::oneof::exchange_authorization_code_response::Result as ExchangeResult;

use std::time::Duration;

use grpc_nats_micro::client::{self, RequestError};
use grpc_nats_micro::status_codec::ReplyError;
use grpc_nats_micro::{
    ContentType, DiscoveryMetadata, EndpointBinding, MethodName, MethodNameInput, ServiceName, ServiceNameInput,
    SubjectPrefix, SubjectPrefixInput,
};
use nkeys::XKey;
use trogon_nats::{DottedNatsToken, NatsToken};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

use super::super::callback::{AuthorizationCodeExchanger, CallbackSealer, SealedCallbackMaterial};
use super::super::store::AttemptStore;

pub use super::constants::DEFAULT_EXCHANGE_TIMEOUT;
use super::constants::{CAPSULE_REF_LEN, EXCHANGE_METHOD, MAX_SEALED_MATERIAL_LEN, SERVICE_NAME, SUBJECT_DOMAIN};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExchangeRouteError {
    #[error("tenant account is not a valid NATS subject token: {0}")]
    Tenant(String),
    #[error("connections service id is not a valid NATS subject token: {0}")]
    Caller(String),
    #[error("invalid exchange reply inbox: {0}")]
    Inbox(String),
    #[error("invalid code exchange route: {0}")]
    Route(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ExchangeConnectError {
    #[error(transparent)]
    Route(#[from] ExchangeRouteError),
    #[error(transparent)]
    Connect(#[from] trogon_nats::ConnectError),
}

/// Connects the exchange caller with its required service-scoped inbox.
///
/// The composition root must use this (or the equivalent
/// `connect_with_inbox_prefix` call) so replies stay inside
/// `_INBOX.{tenant}.service.{caller}`.
pub async fn connect_exchange_client(
    config: &trogon_nats::NatsConfig,
    connection_timeout: Duration,
    route: &ExchangeRoute,
) -> Result<async_nats::Client, ExchangeConnectError> {
    let inbox = route.inbox_prefix()?;
    Ok(trogon_nats::connect_with_inbox_prefix(config, connection_timeout, &inbox).await?)
}

/// The protected secrets-exchange route for one tenant and one registered
/// connections-service caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExchangeRoute {
    tenant: NatsToken,
    caller: NatsToken,
}

impl ExchangeRoute {
    pub fn new(tenant: impl AsRef<str>, caller: impl AsRef<str>) -> Result<Self, ExchangeRouteError> {
        let tenant = NatsToken::new(tenant).map_err(|error| ExchangeRouteError::Tenant(error.to_string()))?;
        let caller = NatsToken::new(caller).map_err(|error| ExchangeRouteError::Caller(error.to_string()))?;
        let route = Self { tenant, caller };
        let _: DottedNatsToken = route.inbox_prefix()?;
        let _ = route.endpoint()?;
        Ok(route)
    }

    /// The caller's service-scoped reply inbox.
    ///
    /// The NATS connection used by the exchanger must be created with this
    /// exact inbox prefix; the secrets service admits no other reply subject.
    pub fn inbox_prefix(&self) -> Result<DottedNatsToken, ExchangeRouteError> {
        DottedNatsToken::new(format!("_INBOX.{}.service.{}", self.tenant, self.caller))
            .map_err(|error| ExchangeRouteError::Inbox(error.to_string()))
    }

    pub fn subject(&self) -> String {
        format!(
            "{}.{SUBJECT_DOMAIN}.service.{}.{SERVICE_NAME}.{EXCHANGE_METHOD}",
            self.tenant, self.caller
        )
    }

    pub fn endpoint(&self) -> Result<EndpointBinding, ExchangeRouteError> {
        let prefix = SubjectPrefix::from_input(&SubjectPrefixInput::new(format!(
            "{}.{SUBJECT_DOMAIN}.service.{}",
            self.tenant, self.caller
        )))
        .map_err(|error| ExchangeRouteError::Route(error.to_string()))?;
        let service = ServiceName::from_input(&ServiceNameInput::new(SERVICE_NAME))
            .map_err(|error| ExchangeRouteError::Route(error.to_string()))?;
        let method = MethodName::from_input(&MethodNameInput::new(EXCHANGE_METHOD))
            .map_err(|error| ExchangeRouteError::Route(error.to_string()))?;
        EndpointBinding::new(&prefix, &service, method, DiscoveryMetadata::default())
            .map_err(|error| ExchangeRouteError::Route(error.to_string()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExchangeClientError {
    #[error("code exchange request is invalid: {0}")]
    InvalidRequest(String),
    #[error("code exchange is unavailable: {0}")]
    Unavailable(String),
    #[error("code exchange was refused: {0}")]
    Refused(String),
    #[error("code exchange returned an invalid response: {0}")]
    InvalidResponse(String),
}

/// NATS client for the protected `ExchangeAuthorizationCode` operation.
///
/// There is deliberately no fallback to a grant resolve or any other custody
/// operation. A failure is an exchange failure.
#[derive(Clone)]
pub struct NatsAuthorizationCodeExchanger {
    tenant: NatsToken,
    client: async_nats::Client,
    endpoint: EndpointBinding,
    timeout: Duration,
}

impl NatsAuthorizationCodeExchanger {
    pub fn new(client: async_nats::Client, route: &ExchangeRoute) -> Result<Self, ExchangeRouteError> {
        Ok(Self {
            tenant: route.tenant.clone(),
            client,
            endpoint: route.endpoint()?,
            timeout: DEFAULT_EXCHANGE_TIMEOUT,
        })
    }

    pub(crate) fn tenant(&self) -> &str {
        self.tenant.as_str()
    }

    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl AuthorizationCodeExchanger for NatsAuthorizationCodeExchanger {
    type Error = ExchangeClientError;

    async fn exchange(
        &self,
        request: exchange_v1::ExchangeAuthorizationCodeRequest,
    ) -> Result<exchange_v1::ExchangeAuthorizationCodeResponse, Self::Error> {
        validate_exchange_request(&request)?;
        let response: exchange_v1::ExchangeAuthorizationCodeResponse = client::request(
            &self.client,
            &self.endpoint,
            ContentType::Protobuf,
            &request,
            self.timeout,
        )
        .await
        .map_err(map_request_error)?;
        validate_exchange_response(&response)?;
        Ok(response)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExchangeXkeyError {
    #[error("connections service xkey seed is invalid")]
    SenderSeed,
    #[error("secrets service xkey public key is invalid")]
    RecipientPublicKey,
    #[error("connections service xkey is not registered: {0}")]
    NotRegistered(String),
    #[error("xkey sealing failed")]
    Seal,
}

/// The connections service's registered private xkey.
#[derive(Clone)]
pub struct ConnectionsServiceXkey(XKey);

impl ConnectionsServiceXkey {
    pub fn from_seed(seed: &str) -> Result<Self, ExchangeXkeyError> {
        XKey::from_seed(seed)
            .map(Self)
            .map_err(|_| ExchangeXkeyError::SenderSeed)
    }

    pub fn public_key(&self) -> String {
        self.0.public_key()
    }

    fn seal(&self, plaintext: &[u8], recipient: &SecretsServiceXkey) -> Result<Vec<u8>, ExchangeXkeyError> {
        self.0
            .seal(plaintext, &recipient.0)
            .map_err(|_| ExchangeXkeyError::Seal)
    }
}

impl std::fmt::Debug for ConnectionsServiceXkey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ConnectionsServiceXkey")
            .field(&self.0.public_key())
            .finish()
    }
}

/// The secrets service's pinned public xkey, the only recipient of callback
/// material.
#[derive(Clone)]
pub struct SecretsServiceXkey(XKey);

impl SecretsServiceXkey {
    pub fn from_public_key(raw: &str) -> Result<Self, ExchangeXkeyError> {
        XKey::from_public_key(raw)
            .map(Self)
            .map_err(|_| ExchangeXkeyError::RecipientPublicKey)
    }

    pub fn public_key(&self) -> String {
        self.0.public_key()
    }
}

impl std::fmt::Debug for SecretsServiceXkey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SecretsServiceXkey").field(&self.0.public_key()).finish()
    }
}

/// Authoritative source of the caller xkeys the secrets service has
/// registered. Production must back this with the secrets-service caller
/// registry; a static set is suitable only for a fixed deployment.
pub trait XkeyRegistration {
    type Error: std::error::Error + Send + Sync + 'static;

    fn require_registered(&self, public_key: &str) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

#[derive(Clone, Debug, Default)]
pub struct StaticXkeyRegistration {
    registered: std::collections::BTreeSet<String>,
}

impl StaticXkeyRegistration {
    pub fn new(registered: impl IntoIterator<Item = String>) -> Self {
        Self {
            registered: registered.into_iter().collect(),
        }
    }
}

impl XkeyRegistration for StaticXkeyRegistration {
    type Error = ExchangeXkeyError;

    async fn require_registered(&self, public_key: &str) -> Result<(), Self::Error> {
        if self.registered.contains(public_key) {
            Ok(())
        } else {
            Err(ExchangeXkeyError::NotRegistered(public_key.to_owned()))
        }
    }
}

/// Seals callback code and state to the secrets service xkey, after proving the
/// sender xkey is registered. An unregistered sender is never used.
#[derive(Clone)]
pub struct XkeyCallbackSealer<R> {
    sender: ConnectionsServiceXkey,
    recipient: SecretsServiceXkey,
    registration: R,
}

impl<R> XkeyCallbackSealer<R> {
    pub const fn new(sender: ConnectionsServiceXkey, recipient: SecretsServiceXkey, registration: R) -> Self {
        Self {
            sender,
            recipient,
            registration,
        }
    }
}

impl<R> CallbackSealer for XkeyCallbackSealer<R>
where
    R: XkeyRegistration + Send + Sync,
{
    type Error = ExchangeXkeyError;

    async fn seal(&self, code: &str, state: &str) -> Result<SealedCallbackMaterial, Self::Error> {
        self.registration
            .require_registered(&self.sender.public_key())
            .await
            .map_err(|_| ExchangeXkeyError::NotRegistered(self.sender.public_key()))?;
        let xkey_sealed_code = self.sender.seal(code.as_bytes(), &self.recipient)?;
        let xkey_sealed_state = self.sender.seal(state.as_bytes(), &self.recipient)?;
        if xkey_sealed_code.is_empty() || xkey_sealed_state.is_empty() {
            return Err(ExchangeXkeyError::Seal);
        }
        Ok(SealedCallbackMaterial {
            xkey_sealed_code,
            xkey_sealed_state,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GuardedExchangeError<S, X>
where
    S: std::error::Error,
    X: std::error::Error,
{
    #[error("attempt authority is unavailable: {0}")]
    Authority(S),
    #[error("code exchange is not bound to the committed attempt")]
    Rejected,
    #[error(transparent)]
    Exchange(X),
}

/// Re-reads the authoritative attempt before every exchange and proves the
/// request is exactly the committed write-ahead intent. This is the production
/// gate: no exchange leaves unless the attempt is Exchanging and every pinned
/// fact matches.
#[derive(Clone)]
pub struct GuardedAuthorizationCodeExchanger<S, X> {
    store: S,
    parent: types::ProjectResourceParent,
    inner: X,
}

impl<S, X> GuardedAuthorizationCodeExchanger<S, X> {
    pub const fn new(store: S, parent: types::ProjectResourceParent, inner: X) -> Self {
        Self { store, parent, inner }
    }
}

impl<S, X> AuthorizationCodeExchanger for GuardedAuthorizationCodeExchanger<S, X>
where
    S: AttemptStore + Send + Sync,
    X: AuthorizationCodeExchanger + Send + Sync,
{
    type Error = GuardedExchangeError<S::Error, X::Error>;

    async fn exchange(
        &self,
        request: exchange_v1::ExchangeAuthorizationCodeRequest,
    ) -> Result<exchange_v1::ExchangeAuthorizationCodeResponse, Self::Error> {
        let attempt_ref = request.attempt_ref.as_option().ok_or(GuardedExchangeError::Rejected)?;
        let attempt_id = attempt_ref
            .attempt_id
            .as_option()
            .map(|id| id.value.as_str())
            .filter(|id| !id.is_empty())
            .ok_or(GuardedExchangeError::Rejected)?;
        if attempt_ref.resource_parent.as_option() != Some(&self.parent) {
            return Err(GuardedExchangeError::Rejected);
        }
        let (state, _) = self
            .store
            .load_attempt(&self.parent, attempt_id)
            .await
            .map_err(GuardedExchangeError::Authority)?;
        let attempt = state.present().ok_or(GuardedExchangeError::Rejected)?;
        if attempt.phase.as_known() != Some(attempts_v1::AuthorizationAttemptPhase::Exchanging)
            || attempt.exchange_origin.as_option().is_none()
            || !request_matches_attempt(&request, attempt, &self.parent)
        {
            return Err(GuardedExchangeError::Rejected);
        }
        self.inner
            .exchange(request)
            .await
            .map_err(GuardedExchangeError::Exchange)
    }
}

fn request_matches_attempt(
    request: &exchange_v1::ExchangeAuthorizationCodeRequest,
    attempt: &trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt,
    parent: &types::ProjectResourceParent,
) -> bool {
    let Some(attempt_ref) = request.attempt_ref.as_option() else {
        return false;
    };
    let Some(target) = attempt.target.as_option() else {
        return false;
    };
    let Some(committed_request) = attempt.request.as_option() else {
        return false;
    };
    let expected_digest = committed_request
        .discovery
        .as_option()
        .and_then(|discovery| discovery.authorization_server_metadata_digest.as_option());
    attempt_ref.resource_parent.as_option() == Some(parent)
        && attempt.resource_parent.as_option() == Some(parent)
        && attempt.attempt_id.as_option() == attempt_ref.attempt_id.as_option()
        && attempt.capsule_ref.as_option() == request.capsule_ref.as_option()
        && target.provider_app.as_option() == request.provider_app.as_option()
        && target.connector_release.as_option() == request.connector_release.as_option()
        && committed_request.redirect_uri.as_option().map(|uri| uri.value.as_str())
            == Some(request.redirect_uri.as_str())
        && committed_request.resource.as_option() == request.resource.as_option()
        && expected_digest == request.authorization_server_metadata_digest.as_option()
        && !request.xkey_sealed_code.is_empty()
        && !request.xkey_sealed_state.is_empty()
}

fn validate_exchange_request(
    request: &exchange_v1::ExchangeAuthorizationCodeRequest,
) -> Result<(), ExchangeClientError> {
    let attempt_ref = request
        .attempt_ref
        .as_option()
        .ok_or_else(|| ExchangeClientError::InvalidRequest("attempt reference".to_owned()))?;
    if attempt_ref.attempt_id.as_option().is_none_or(|id| id.value.is_empty()) {
        return Err(ExchangeClientError::InvalidRequest("attempt id".to_owned()));
    }
    if attempt_ref
        .resource_parent
        .as_option()
        .and_then(|parent| parent.project_id.as_option())
        .is_none_or(|project| project.value.is_empty())
    {
        return Err(ExchangeClientError::InvalidRequest("attempt project".to_owned()));
    }
    if request
        .capsule_ref
        .as_option()
        .is_none_or(|capsule| capsule.id.len() != CAPSULE_REF_LEN)
    {
        return Err(ExchangeClientError::InvalidRequest("capsule reference".to_owned()));
    }
    if request.provider_app.as_option().is_none() || request.connector_release.as_option().is_none() {
        return Err(ExchangeClientError::InvalidRequest(
            "provider app or release".to_owned(),
        ));
    }
    validate_redirect_uri(&request.redirect_uri)?;
    if request.xkey_sealed_code.is_empty()
        || request.xkey_sealed_code.len() > MAX_SEALED_MATERIAL_LEN
        || request.xkey_sealed_state.is_empty()
        || request.xkey_sealed_state.len() > MAX_SEALED_MATERIAL_LEN
    {
        return Err(ExchangeClientError::InvalidRequest("sealed material".to_owned()));
    }
    Ok(())
}

fn validate_redirect_uri(redirect_uri: &str) -> Result<(), ExchangeClientError> {
    let parsed =
        url::Url::parse(redirect_uri).map_err(|_| ExchangeClientError::InvalidRequest("redirect URI".to_owned()))?;
    let loopback = match parsed.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        Some(url::Host::Domain(domain)) => domain == "localhost",
        None => false,
    };
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && loopback) {
        return Err(ExchangeClientError::InvalidRequest("redirect URI scheme".to_owned()));
    }
    if parsed.fragment().is_some() {
        return Err(ExchangeClientError::InvalidRequest("redirect URI fragment".to_owned()));
    }
    Ok(())
}

fn validate_exchange_response(
    response: &exchange_v1::ExchangeAuthorizationCodeResponse,
) -> Result<(), ExchangeClientError> {
    match response.result.as_ref() {
        Some(ExchangeResult::Staged(staged)) => {
            let staged_secret = staged.staged_secret_ref.as_option();
            let bundle_ref = staged
                .bundle
                .as_option()
                .and_then(|bundle| bundle.secret_version_ref.as_option());
            match (staged_secret, bundle_ref) {
                (Some(staged_secret), Some(bundle_ref))
                    if !staged_secret.id.is_empty()
                        && bundle_ref.version > 0
                        && bundle_ref.secret.as_option() == Some(staged_secret) =>
                {
                    Ok(())
                }
                _ => Err(ExchangeClientError::InvalidResponse(
                    "staged bundle does not match its secret".to_owned(),
                )),
            }
        }
        Some(ExchangeResult::Failed(failure)) => match failure.reason.as_known() {
            Some(reason) if reason != exchange_v1::ExchangeFailureReason::Unspecified => Ok(()),
            _ => Err(ExchangeClientError::InvalidResponse(
                "exchange failure reason is invalid".to_owned(),
            )),
        },
        None => Err(ExchangeClientError::InvalidResponse(
            "response carried no result".to_owned(),
        )),
    }
}

fn map_request_error(error: RequestError<async_nats::client::RequestError>) -> ExchangeClientError {
    match error {
        RequestError::Encode(error) => ExchangeClientError::InvalidResponse(format!("request encoding: {error}")),
        RequestError::Timeout { subject } => {
            ExchangeClientError::Unavailable(format!("request to {subject} timed out"))
        }
        RequestError::Transport { subject, error } => {
            ExchangeClientError::Unavailable(format!("request to {subject} failed: {error}"))
        }
        RequestError::Reply(ReplyError::Service(service)) => {
            ExchangeClientError::Refused(format!("{} ({})", service.message(), service.code()))
        }
        RequestError::Reply(error) => ExchangeClientError::InvalidResponse(error.to_string()),
    }
}
