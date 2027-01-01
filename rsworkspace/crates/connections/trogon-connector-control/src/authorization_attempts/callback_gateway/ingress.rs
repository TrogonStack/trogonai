//! Transport-neutral native Connector OAuth callback ingress.
//!
//! The gateway owns the platform session and the browser cookie. This module
//! accepts only the verified session context and raw HTTP inputs, derives every
//! authority itself, routes the verified attempt to its custody project, and
//! dispatches before it returns any effect. No tenant, principal, project,
//! digest, or destination is read from callback query parameters.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use uuid::Uuid;

use super::super::callback::{
    CallbackError, CallbackReply, CallbackRequest, CallbackService, CallbackSession, CallbackStateVerifier,
    ClaimedCallback, VerifiedCallbackState,
};
use super::super::post_exchange::PostExchangeRequest;
use super::binding::{BROWSER_COOKIE_MAX_AGE_SECONDS, BrowserCookie};
use super::directory::AttemptProjectDirectory;
use super::state::CallbackStateAuthority;

use super::constants::{
    MAX_CLIENT_ID_LEN, MAX_CODE_LEN, MAX_ERROR_LEN, MAX_ISSUER_LEN, MAX_QUERY_LEN, MAX_SESSION_COMPONENT_LEN,
    MAX_STATE_LEN,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GatewaySessionError {
    #[error("verified session tenant is invalid")]
    Tenant,
    #[error("verified session principal is invalid")]
    Principal,
}

/// The platform session the gateway has already authenticated.
///
/// Only the gateway's session authority may construct this, after validating
/// its opaque session cookie. Callback query parameters never populate it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedGatewaySession {
    tenant_account_id: String,
    principal_id: String,
}

impl VerifiedGatewaySession {
    pub fn from_verified_session(
        tenant_account_id: impl Into<String>,
        principal_id: impl Into<String>,
    ) -> Result<Self, GatewaySessionError> {
        let tenant_account_id = tenant_account_id.into();
        let principal_id = principal_id.into();
        if !valid_component(&tenant_account_id) {
            return Err(GatewaySessionError::Tenant);
        }
        if !valid_component(&principal_id) {
            return Err(GatewaySessionError::Principal);
        }
        Ok(Self {
            tenant_account_id,
            principal_id,
        })
    }

    pub fn tenant_account_id(&self) -> &str {
        &self.tenant_account_id
    }

    pub fn principal_id(&self) -> &str {
        &self.principal_id
    }

    fn into_callback(self) -> CallbackSession {
        CallbackSession {
            tenant_account_id: self.tenant_account_id,
            principal_id: self.principal_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallbackQueryError {
    #[error("callback query is too large")]
    TooLarge,
    #[error("callback query has an unknown parameter")]
    UnknownParameter,
    #[error("callback query repeats a parameter")]
    DuplicateParameter,
    #[error("callback state is missing or invalid")]
    State,
    #[error("callback response is invalid")]
    Response,
}

/// The only callback query parameters the route accepts.
#[derive(Clone, PartialEq, Eq)]
pub struct CallbackQuery {
    pub state: String,
    pub code: Option<String>,
    pub provider_error: Option<String>,
    pub response_issuer: Option<String>,
    pub response_client_id: Option<String>,
}

impl CallbackQuery {
    pub fn parse(raw_query: &str) -> Result<Self, CallbackQueryError> {
        if raw_query.len() > MAX_QUERY_LEN {
            return Err(CallbackQueryError::TooLarge);
        }
        let mut state = None;
        let mut code = None;
        let mut provider_error = None;
        let mut response_issuer = None;
        let mut response_client_id = None;
        for (name, value) in url::form_urlencoded::parse(raw_query.as_bytes()) {
            let slot = match name.as_ref() {
                "state" => &mut state,
                "code" => &mut code,
                "error" => &mut provider_error,
                "iss" => &mut response_issuer,
                "client_id" => &mut response_client_id,
                _ => return Err(CallbackQueryError::UnknownParameter),
            };
            if slot.is_some() {
                return Err(CallbackQueryError::DuplicateParameter);
            }
            *slot = Some(value.into_owned());
        }
        let state = state
            .filter(|state| !state.is_empty() && state.len() <= MAX_STATE_LEN)
            .ok_or(CallbackQueryError::State)?;
        if code.as_ref().is_some_and(|code| code.len() > MAX_CODE_LEN)
            || provider_error.as_ref().is_some_and(|error| error.len() > MAX_ERROR_LEN)
            || response_issuer
                .as_ref()
                .is_some_and(|issuer| issuer.len() > MAX_ISSUER_LEN)
        {
            return Err(CallbackQueryError::Response);
        }
        if response_client_id.as_ref().is_some_and(|id| {
            code.as_deref().is_none_or(str::is_empty)
                || id.is_empty()
                || id.len() > MAX_CLIENT_ID_LEN
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~' | b'-'))
        }) || (code.is_some() && provider_error.is_some())
        {
            return Err(CallbackQueryError::Response);
        }
        Ok(Self {
            state,
            code: code.filter(|code| !code.is_empty()),
            provider_error: provider_error.filter(|error| !error.is_empty()),
            response_issuer: response_issuer.filter(|issuer| !issuer.is_empty()),
            response_client_id,
        })
    }
}

impl std::fmt::Debug for CallbackQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackQuery")
            .field("state", &"<redacted>")
            .field("code", &self.code.as_ref().map(|_| "<redacted>"))
            .field("provider_error", &self.provider_error.as_ref().map(|_| "<redacted>"))
            .field("response_issuer", &self.response_issuer)
            .field(
                "response_client_id",
                &self.response_client_id.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Raw callback inputs after the gateway has authenticated the session.
#[derive(Clone, Debug)]
pub struct GatewayCallbackRequest {
    pub raw_query: String,
    pub cookie_header: Option<String>,
    pub session: Option<VerifiedGatewaySession>,
}

impl GatewayCallbackRequest {
    pub fn new(
        raw_query: impl Into<String>,
        cookie_header: Option<String>,
        session: Option<VerifiedGatewaySession>,
    ) -> Self {
        Self {
            raw_query: raw_query.into(),
            cookie_header,
            session,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CallbackIngressReply {
    /// Unknown, malformed, expired, mis-bound or replayed callback. The HTTP
    /// edge must emit one identical response for every such case.
    Neutral,
    Claimed(ClaimedCallback),
}

#[derive(Debug, thiserror::Error)]
pub enum CallbackIngressError<S, D>
where
    S: std::error::Error,
    D: std::error::Error,
{
    #[error("state verification is unavailable: {0}")]
    State(S),
    #[error("attempt routing is unavailable: {0}")]
    Directory(D),
    #[error(transparent)]
    Dispatch(#[from] CallbackError),
}

trait ErasedDispatch: Send + Sync {
    fn dispatch<'a>(
        &'a self,
        verified: VerifiedCallbackState,
        request: CallbackRequest,
    ) -> BoxFuture<'a, Result<CallbackReply, CallbackError>>;
}

impl<S, V, B, R, Se, X> ErasedDispatch for CallbackService<S, V, B, R, Se, X>
where
    S: super::super::store::AttemptStore + Send + Sync + 'static,
    S::Error: super::super::callback::CallbackStoreError,
    V: CallbackStateVerifier + Send + Sync + 'static,
    B: super::super::callback::CallbackBindings + Send + Sync + 'static,
    R: super::super::callback::CallbackExchangeRoutes + Send + Sync + 'static,
    Se: super::super::callback::CallbackSealer + Send + Sync + 'static,
    X: super::super::callback::AuthorizationCodeExchanger + Send + Sync + 'static,
{
    fn dispatch<'a>(
        &'a self,
        verified: VerifiedCallbackState,
        request: CallbackRequest,
    ) -> BoxFuture<'a, Result<CallbackReply, CallbackError>> {
        Box::pin(self.handle_verified(verified, request))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallbackServicePoolError {
    #[error("project parent is invalid")]
    InvalidProject,
    #[error("a callback service is already registered for project '{0}'")]
    DuplicateProject(String),
    #[error("a staged callback continuation is already registered for project '{0}'")]
    DuplicateContinuation(String),
}

/// Continues setup for a callback that won the durable claim and staged a
/// credential. The session carries the initiating principal verified by that
/// claim. Implementations must preserve attempt-scoped authority at every step.
pub trait StagedCallbackContinuation: Send + Sync {
    fn continue_staged<'a>(
        &'a self,
        session: &'a VerifiedGatewaySession,
        request: PostExchangeRequest,
    ) -> BoxFuture<'a, Result<(), CallbackError>>;
}

struct ProjectCallback {
    service: Box<dyn ErasedDispatch>,
    continuation: Option<Arc<dyn StagedCallbackContinuation>>,
}

impl ProjectCallback {
    async fn dispatch(
        &self,
        verified: VerifiedCallbackState,
        request: CallbackRequest,
        session: &VerifiedGatewaySession,
    ) -> Result<CallbackReply, CallbackError> {
        let reply = self.service.dispatch(verified, request).await?;
        if let Some(continuation) = &self.continuation
            && let CallbackReply::Claimed(claimed) = &reply
            && let Some(request) = PostExchangeRequest::from_claimed(claimed)
        {
            // The callback claim and staged credential are already durable. A
            // continuation failure must not turn that committed claim into a
            // neutral response or invite the browser to replay a single-use
            // callback. Recovery resumes from the attempt's durable phase.
            let attempt_id = request.attempt_id.value.clone();
            if let Err(error) = continuation.continue_staged(session, request).await {
                tracing::warn!(
                    %error,
                    %attempt_id,
                    "staged callback continuation failed; durable attempt recovery is required"
                );
            }
        }
        Ok(reply)
    }
}

/// Project-scoped callback services keyed by their custody project.
#[derive(Default)]
pub struct CallbackServicePool {
    services: BTreeMap<String, ProjectCallback>,
}

impl CallbackServicePool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert<S, V, B, R, Se, X>(
        &mut self,
        service: CallbackService<S, V, B, R, Se, X>,
    ) -> Result<(), CallbackServicePoolError>
    where
        S: super::super::store::AttemptStore + Send + Sync + 'static,
        S::Error: super::super::callback::CallbackStoreError,
        V: CallbackStateVerifier + Send + Sync + 'static,
        B: super::super::callback::CallbackBindings + Send + Sync + 'static,
        R: super::super::callback::CallbackExchangeRoutes + Send + Sync + 'static,
        Se: super::super::callback::CallbackSealer + Send + Sync + 'static,
        X: super::super::callback::AuthorizationCodeExchanger + Send + Sync + 'static,
    {
        let project = service
            .parent()
            .project_id
            .as_option()
            .map(|id| id.value.clone())
            .filter(|id| !id.is_empty())
            .ok_or(CallbackServicePoolError::InvalidProject)?;
        if self.services.contains_key(&project) {
            return Err(CallbackServicePoolError::DuplicateProject(project));
        }
        self.services.insert(
            project,
            ProjectCallback {
                service: Box::new(service),
                continuation: None,
            },
        );
        Ok(())
    }

    /// Binds a continuation to an existing project callback service.
    pub fn with_continuation(
        mut self,
        parent: &types::ProjectResourceParent,
        continuation: Arc<dyn StagedCallbackContinuation>,
    ) -> Result<Self, CallbackServicePoolError> {
        let project = parent
            .project_id
            .as_option()
            .ok_or(CallbackServicePoolError::InvalidProject)?;
        let registered = self
            .services
            .get_mut(&project.value)
            .ok_or(CallbackServicePoolError::InvalidProject)?;
        if registered.continuation.is_some() {
            return Err(CallbackServicePoolError::DuplicateContinuation(project.value.clone()));
        }
        registered.continuation = Some(continuation);
        Ok(self)
    }

    fn get(&self, parent: &types::ProjectResourceParent) -> Option<&ProjectCallback> {
        let project = parent.project_id.as_option()?.value.as_str();
        self.services.get(project)
    }
}

/// Composes session/cookie ownership, rotated state verification, authoritative
/// attempt routing, and project-scoped dispatch.
pub struct CallbackIngress<A, D> {
    state: A,
    directory: D,
    services: CallbackServicePool,
}

impl<A, D> CallbackIngress<A, D>
where
    A: CallbackStateAuthority,
    D: AttemptProjectDirectory,
{
    pub const fn new(state: A, directory: D, services: CallbackServicePool) -> Self {
        Self {
            state,
            directory,
            services,
        }
    }

    /// Handles one callback delivery.
    ///
    /// Every rejection is [`CallbackIngressReply::Neutral`] and has no effect.
    /// The winning delivery's durable claim and write-ahead exchange complete
    /// before this returns a claimed reply.
    pub async fn handle(
        &self,
        request: GatewayCallbackRequest,
    ) -> Result<CallbackIngressReply, CallbackIngressError<A::Error, D::Error>> {
        let Some(session) = request.session else {
            return Ok(CallbackIngressReply::Neutral);
        };
        let tenant_account_id = session.tenant_account_id().to_owned();
        let Some(cookie) = request
            .cookie_header
            .as_deref()
            .and_then(BrowserCookie::from_cookie_header)
        else {
            return Ok(CallbackIngressReply::Neutral);
        };
        let Ok(query) = CallbackQuery::parse(&request.raw_query) else {
            return Ok(CallbackIngressReply::Neutral);
        };
        let Some(verified) = self
            .state
            .verify_for(&tenant_account_id, &query.state)
            .await
            .map_err(CallbackIngressError::State)?
        else {
            return Ok(CallbackIngressReply::Neutral);
        };
        let Some(parent) = self
            .directory
            .lookup(&tenant_account_id, &verified.attempt_id.value)
            .await
            .map_err(CallbackIngressError::Directory)?
        else {
            return Ok(CallbackIngressReply::Neutral);
        };
        let Some(service) = self.services.get(&parent) else {
            return Ok(CallbackIngressReply::Neutral);
        };
        let callback_request = CallbackRequest {
            delivery_id: Uuid::new_v4().to_string(),
            state: query.state,
            code: query.code,
            provider_error: query.provider_error,
            response_issuer: query.response_issuer,
            response_client_id: query.response_client_id,
            browser_cookie: Some(cookie.value().to_owned()),
            session: session.clone().into_callback(),
        };
        let reply = service.dispatch(verified, callback_request, &session).await?;
        Ok(match reply {
            CallbackReply::Neutral => CallbackIngressReply::Neutral,
            CallbackReply::Claimed(claimed) => CallbackIngressReply::Claimed(claimed),
        })
    }
}

fn valid_component(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_SESSION_COMPONENT_LEN && !value.chars().any(char::is_control)
}

/// Keeps the cookie lifetime next to the ingress that consumes it.
pub const fn browser_cookie_max_age() -> u32 {
    BROWSER_COOKIE_MAX_AGE_SECONDS
}
