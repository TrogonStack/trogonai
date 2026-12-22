use std::sync::{Arc, OnceLock};

use a2a_auth_callout::{
    AudienceAccount,
    credentials::oidc::{BearerToken, OidcIssuerUrl, OidcVerifier},
};
use axum::{
    Json, Router,
    extract::{FromRequestParts, Query, Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http::{
    HeaderMap, HeaderValue, Method, StatusCode,
    header::{
        ALLOW, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, LOCATION, ORIGIN, REFERRER_POLICY, RETRY_AFTER, SET_COOKIE,
    },
};
use serde::{Deserialize, Serialize};
use trogon_dashboard_auth::features::{CAPABILITIES_PATH, DashboardFeature, DashboardFeatures};
use trogon_dashboard_auth::proxy::TrustedProxy;
use trogon_dashboard_auth::{
    AUTHENTICATION_CONFIG_PATH, OidcScopeSource, PublicAuthenticationMechanism, PublicDashboardAuthentication,
    WELL_KNOWN_AUTHENTICATION_PATH,
};

use super::config::{ClientId, ClientSecret, PublicUrl, SessionLifetime, TokenEntry};
use super::constants::{
    CALLBACK_PATH, LOGIN_PATH, LOGOUT_PATH, SESSION_COOKIE, SESSION_PATH, TRANSACTION_LIFETIME,
    UNAVAILABLE_RETRY_AFTER_SECS,
};
use super::cookies;
use super::provider::ProviderMetadata;
use super::return_to::ReturnTo;
use super::secrets::{BindingKey, BrowserBinding, CodeVerifier, Nonce, OAuthState};
use super::store::{self, BrowserSessions, PendingSignIn, Replacement, SessionIdentity, Transactions};

/// Everything the sign-in routes need, already discovered and parsed.
pub struct SignInSetup {
    pub public_url: PublicUrl,
    pub client_id: ClientId,
    pub client_secret: ClientSecret,
    pub session_lifetime: SessionLifetime,
    pub issuer: OidcIssuerUrl,
    pub provider: ProviderMetadata,
    /// Verifies ID tokens: the Board issuer with the client id as the audience.
    pub id_tokens: Arc<dyn OidcVerifier>,
    pub tenant: AudienceAccount,
    pub http: reqwest::Client,
}

/// Browser sign-in: the routes under `/auth/` and the `Origin` guard for cookie-authenticated writes.
pub struct BrowserSignIn {
    public_url: PublicUrl,
    redirect_uri: url::Url,
    client_id: ClientId,
    client_secret: ClientSecret,
    binding: BindingKey,
    session_lifetime: SessionLifetime,
    issuer: OidcIssuerUrl,
    provider: ProviderMetadata,
    id_tokens: Arc<dyn OidcVerifier>,
    tenant: AudienceAccount,
    http: reqwest::Client,
    sessions: BrowserSessions,
    transactions: Transactions,
}

/// Browser sign-in as the routes and the authority see it. It stays empty until the IdP and the session store first
/// answer; until then every sign-in route answers 503 and no session cookie authenticates anything.
#[derive(Clone)]
pub struct SignInReadiness {
    public_url: PublicUrl,
    ready: Arc<OnceLock<Arc<BrowserSignIn>>>,
}

#[derive(Clone)]
struct AuthenticationDiscovery {
    authentication: PublicDashboardAuthentication,
    readiness: Option<SignInReadiness>,
}

impl SignInReadiness {
    /// Sign-in that is configured but has not reached the IdP and the session store yet.
    pub fn pending(public_url: PublicUrl) -> Self {
        Self {
            public_url,
            ready: Arc::new(OnceLock::new()),
        }
    }

    /// Sign-in that is ready from the start.
    pub fn ready(sign_in: Arc<BrowserSignIn>) -> Self {
        let readiness = Self::pending(sign_in.public_url.clone());
        readiness.set(sign_in);
        readiness
    }

    /// Makes sign-in available. Only the first call counts; sign-in never goes back to pending.
    pub fn set(&self, sign_in: Arc<BrowserSignIn>) {
        let _ = self.ready.set(sign_in);
    }

    pub fn get(&self) -> Option<&Arc<BrowserSignIn>> {
        self.ready.get()
    }

    /// The session store cookies resolve against, once sign-in is ready.
    pub fn sessions(&self) -> Option<&BrowserSessions> {
        self.get().map(|sign_in| &sign_in.sessions)
    }

    /// Adds the sign-in routes and guards every route of `router` against cross-origin cookie writes. The guard
    /// needs only the configured origin, so it holds while sign-in is still pending.
    fn mount(self, router: Router, features: DashboardFeatures) -> Router {
        let routes = Router::new()
            .route(LOGIN_PATH, get(login).head(head_refused))
            .route(CALLBACK_PATH, get(callback).head(head_refused))
            .route(SESSION_PATH, get(session))
            .route(
                CAPABILITIES_PATH,
                get(move |ready: Ready, headers: HeaderMap| async move {
                    session_response(resolve_session(ready, headers).await.map(|_| features))
                }),
            )
            .route(LOGOUT_PATH, post(logout))
            .with_state(self.clone());
        router
            .merge(routes)
            .layer(middleware::from_fn_with_state(self, origin_guard))
    }
}

/// The browser routes a gateway mounts, settled at startup.
pub enum BrowserRoutes {
    SignIn(SignInReadiness),
    TrustedProxy(TrustedProxy, PublicUrl),
    WithoutSignIn(TokenEntry),
}

impl BrowserRoutes {
    /// Opt into the whole browser surface at once, independently of native and compatibility APIs.
    pub fn mount(
        self,
        router: Router,
        authentication: Option<PublicDashboardAuthentication>,
        features: &DashboardFeatures,
    ) -> Router {
        if !features.enabled(DashboardFeature::Board) {
            return match self {
                // The ingress can still inject credentials on service requests.
                Self::TrustedProxy(_, public_url) => {
                    router.route_layer(middleware::from_fn_with_state(public_url, proxy_origin_guard))
                }
                _ => router,
            };
        }
        let pages =
            crate::Gateway::dashboard().layer(middleware::map_response(async |reply: Response| no_store(reply)));
        let router = router.merge(pages);
        let capabilities = features.board_capabilities();
        match self {
            Self::SignIn(sign_in) => {
                let router = with_discovery(router, authentication, Some(sign_in.clone()));
                sign_in.mount(router, capabilities)
            }
            Self::TrustedProxy(proxy, public_url) => {
                let capability_view = move |State(proxy): State<TrustedProxy>, headers: HeaderMap| async move {
                    session_response(
                        proxy
                            .authenticate(&headers)
                            .await
                            .map(|_| capabilities)
                            .map_err(|_| StatusCode::UNAUTHORIZED),
                    )
                };
                let routes = Router::new()
                    .route(SESSION_PATH, get(external_session))
                    .route(CAPABILITIES_PATH, get(capability_view))
                    .with_state(proxy);
                with_discovery(router, authentication, None)
                    .merge(routes)
                    .layer(middleware::from_fn_with_state(public_url, proxy_origin_guard))
            }
            Self::WithoutSignIn(token_entry) => router
                .route(SESSION_PATH, get(move || async move { without_sign_in(token_entry) }))
                .route(
                    CAPABILITIES_PATH,
                    get(async || no_store(StatusCode::UNAUTHORIZED.into_response())),
                ),
        }
    }
}

fn with_discovery(
    router: Router,
    authentication: Option<PublicDashboardAuthentication>,
    readiness: Option<SignInReadiness>,
) -> Router {
    let Some(authentication) = authentication else {
        return router;
    };
    router.merge(
        Router::new()
            .route(WELL_KNOWN_AUTHENTICATION_PATH, get(public_authentication))
            .route(AUTHENTICATION_CONFIG_PATH, get(public_authentication))
            .with_state(AuthenticationDiscovery {
                authentication,
                readiness,
            }),
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WithoutSignIn {
    token_entry: bool,
}

/// Without sign-in the session route still answers 404, so a page knows there is no sign-in. The body tells it
/// whether it may offer the local development token field; any other answer leaves the field hidden.
fn without_sign_in(token_entry: TokenEntry) -> Response {
    let body = WithoutSignIn {
        token_entry: token_entry == TokenEntry::LocalDevelopment,
    };
    no_store((StatusCode::NOT_FOUND, Json(body)).into_response())
}

fn unavailable() -> Response {
    let mut response = no_store(StatusCode::SERVICE_UNAVAILABLE.into_response());
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from_static(UNAVAILABLE_RETRY_AFTER_SECS));
    response
}

/// The ready sign-in a route needs; a route asked while sign-in is pending answers 503 before it reads anything.
struct Ready(Arc<BrowserSignIn>);

impl FromRequestParts<SignInReadiness> for Ready {
    type Rejection = Response;

    async fn from_request_parts(
        _parts: &mut http::request::Parts,
        readiness: &SignInReadiness,
    ) -> Result<Self, Response> {
        readiness.get().cloned().map(Self).ok_or_else(unavailable)
    }
}

/// Why a callback failed. Only the category is logged; nothing from the IdP reaches the browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    IdpError,
    MissingParameters,
    UnknownState,
    BrowserMismatch,
    Exchange,
    IdToken,
    Nonce,
    AuthorizedParty,
    Issuer,
    Audience,
    Store,
    SignedInElsewhere,
}

impl Failure {
    fn status(self) -> StatusCode {
        match self {
            Self::Exchange => StatusCode::BAD_GATEWAY,
            Self::Store => StatusCode::SERVICE_UNAVAILABLE,
            Self::SignedInElsewhere => StatusCode::CONFLICT,
            _ => StatusCode::BAD_REQUEST,
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::IdpError => "identity provider returned an error",
            Self::MissingParameters => "callback missing code or state",
            Self::UnknownState => "state unknown, replayed or expired",
            Self::BrowserMismatch => "transaction cookie does not match the state",
            Self::Exchange => "code exchange failed",
            Self::IdToken => "ID token verification failed",
            Self::Nonce => "ID token nonce mismatch",
            Self::AuthorizedParty => "ID token authorized party mismatch",
            Self::Issuer => "ID token issuer missing or not the configured issuer",
            Self::Audience => "ID token audience missing or without the client id",
            Self::Store => "sign-in store unavailable",
            Self::SignedInElsewhere => "the browser signed in again in another tab",
        }
    }
}

#[derive(Deserialize)]
struct LoginQuery {
    return_to: Option<String>,
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionView {
    issuer: String,
    subject: String,
    display_name: Option<String>,
    expires_at_ms: u64,
    session_tag: String,
}

/// The `aud` claim: one string or a list.
#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

impl Audience {
    fn contains(&self, client_id: &str) -> bool {
        match self {
            Self::One(audience) => audience == client_id,
            Self::Many(audiences) => audiences.iter().any(|audience| audience == client_id),
        }
    }
}

#[derive(Deserialize)]
struct IdTokenClaims {
    iss: Option<String>,
    aud: Option<Audience>,
    nonce: Option<String>,
    azp: Option<String>,
    preferred_username: Option<String>,
    email: Option<String>,
    name: Option<String>,
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn public_authentication(State(mut discovery): State<AuthenticationDiscovery>) -> Response {
    if let [method] = discovery.authentication.spec.methods.as_mut_slice()
        && let PublicAuthenticationMechanism::Oidc(spec) = &mut method.mechanism
    {
        if let Some(sign_in) = discovery.readiness.as_ref().and_then(SignInReadiness::get) {
            spec.scopes = sign_in
                .provider
                .scope()
                .split_ascii_whitespace()
                .map(str::to_owned)
                .collect();
            spec.scope_source = OidcScopeSource::Effective;
        } else {
            spec.scope_source = OidcScopeSource::Required;
        }
    }
    no_store(Json(discovery.authentication).into_response())
}

fn failure_page(status: StatusCode) -> Response {
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>Sign-in failed</title>\
         <p>Sign-in did not complete.</p><p><a href=\"{LOGIN_PATH}\">Try again</a></p>"
    );
    no_store((status, [(CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response())
}

fn see_other(location: &str) -> Response {
    let mut response = StatusCode::SEE_OTHER.into_response();
    if let Ok(location) = HeaderValue::from_str(location) {
        response.headers_mut().insert(LOCATION, location);
    }
    no_store(response)
}

fn same_origin(headers: &HeaderMap, public_url: &PublicUrl) -> bool {
    let mut origins = headers.get_all(ORIGIN).iter();
    matches!((origins.next(), origins.next()), (Some(origin), None) if origin.as_bytes() == public_url.origin().as_bytes())
}

#[derive(Serialize)]
struct ExternalSignInRequired {
    external: bool,
}

async fn external_session(State(proxy): State<TrustedProxy>, headers: HeaderMap) -> Response {
    let response = match proxy.authenticate(&headers).await {
        Ok(identity) => Json(identity.session()).into_response(),
        Err(_) => (
            StatusCode::UNAUTHORIZED,
            Json(ExternalSignInRequired { external: true }),
        )
            .into_response(),
    };
    no_store(response)
}

/// The ingress injects Authorization from a cookie, so the bearer exemption below does not apply here.
async fn proxy_origin_guard(State(public_url): State<PublicUrl>, request: Request, next: Next) -> Response {
    if !matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS)
        && !same_origin(request.headers(), &public_url)
    {
        return (StatusCode::FORBIDDEN, "cross-origin request refused").into_response();
    }
    next.run(request).await
}

/// Rejects a state-changing request that rides on the session cookie from any other origin.
async fn origin_guard(State(readiness): State<SignInReadiness>, request: Request, next: Next) -> Response {
    let safe = matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let headers = request.headers();
    if !safe
        && !headers.contains_key(AUTHORIZATION)
        && cookies::has_session(headers)
        && !same_origin(headers, &readiness.public_url)
    {
        return (StatusCode::FORBIDDEN, "cross-origin request refused").into_response();
    }
    next.run(request).await
}

/// axum answers HEAD with the GET handler, which would start or spend a sign-in. HEAD must change nothing.
async fn head_refused(_: Ready) -> Response {
    let mut response = no_store(StatusCode::METHOD_NOT_ALLOWED.into_response());
    response.headers_mut().insert(ALLOW, HeaderValue::from_static("GET"));
    response
}

async fn login(Ready(sign_in): Ready, Query(query): Query<LoginQuery>) -> Response {
    match sign_in
        .begin(ReturnTo::parse_or_default(query.return_to.as_deref()))
        .await
    {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(error = %error, "browser sign-in could not start");
            failure_page(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

async fn callback(Ready(sign_in): Ready, headers: HeaderMap, Query(query): Query<CallbackQuery>) -> Response {
    // Each transaction owns its cookie, so it is spent with the transaction, whether or not the sign-in succeeded.
    let spent = query
        .state
        .as_deref()
        .and_then(OAuthState::parse)
        .map(|state| cookies::transaction_name(&state));
    let mut response = match sign_in.complete(&headers, query).await {
        Ok((session, return_to)) => {
            let mut response = see_other(return_to.as_str());
            if let Some(cookie) = cookies::set(SESSION_COOKIE, session.expose(), sign_in.session_lifetime.as_duration())
            {
                response.headers_mut().append(SET_COOKIE, cookie);
            }
            response
        }
        Err(failure) => {
            tracing::warn!(reason = failure.reason(), "browser sign-in callback refused");
            failure_page(failure.status())
        }
    };
    if let Some(name) = spent {
        response.headers_mut().append(SET_COOKIE, cookies::clear(&name));
    }
    response
        .headers_mut()
        .insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

fn session_response<T: Serialize>(result: Result<T, StatusCode>) -> Response {
    no_store(match result {
        Ok(view) => Json(view).into_response(),
        Err(status) => status.into_response(),
    })
}

async fn session(ready: Ready, headers: HeaderMap) -> Response {
    session_response(resolve_session(ready, headers).await)
}

async fn resolve_session(Ready(sign_in): Ready, headers: HeaderMap) -> Result<SessionView, StatusCode> {
    let id = cookies::session_id(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    match sign_in.sessions.resolve(&id).await {
        Ok(Some(identity)) => Ok(SessionView {
            session_tag: id.tag(),
            issuer: identity.issuer,
            subject: identity.subject,
            display_name: identity.display_name,
            expires_at_ms: identity.expires_at_ms,
        }),
        Ok(None) => Err(StatusCode::UNAUTHORIZED),
        Err(error) => {
            tracing::warn!(error = %error, "browser session lookup failed");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

async fn logout(Ready(sign_in): Ready, headers: HeaderMap) -> Response {
    if !same_origin(&headers, &sign_in.public_url) {
        return (StatusCode::FORBIDDEN, "cross-origin request refused").into_response();
    }
    if let Some(id) = cookies::session_id(&headers) {
        // The cookie is shared by every tab: a page showing one person must not end the session another tab
        // signed in since. Nothing is revoked before the page's tag has been checked.
        if !cookies::session_tag_matches(&headers, &id) {
            return no_store(StatusCode::CONFLICT.into_response());
        }
        if let Err(error) = sign_in.sessions.revoke(&id).await {
            tracing::warn!(error = %error, "browser session revocation failed");
            return no_store(StatusCode::SERVICE_UNAVAILABLE.into_response());
        }
    }
    // No clearing Set-Cookie: this response can arrive after another tab signed in, and clearing then would wipe
    // that newer cookie. The revoked id no longer authenticates and the next sign-in overwrites it.
    no_store(StatusCode::NO_CONTENT.into_response())
}

impl BrowserSignIn {
    pub async fn open(js: &async_nats::jetstream::Context, setup: SignInSetup) -> anyhow::Result<Self> {
        let binding = BindingKey::new(&setup.client_secret)
            .ok_or_else(|| anyhow::anyhow!("the OIDC client secret cannot key the browser binding"))?;
        let sessions = BrowserSessions::open(js, setup.issuer.as_str(), setup.tenant.as_str()).await?;
        let transactions = Transactions::open(js).await?;
        Ok(Self {
            redirect_uri: setup.public_url.redirect_uri(),
            public_url: setup.public_url,
            client_id: setup.client_id,
            client_secret: setup.client_secret,
            binding,
            session_lifetime: setup.session_lifetime,
            issuer: setup.issuer,
            provider: setup.provider,
            id_tokens: setup.id_tokens,
            tenant: setup.tenant,
            http: setup.http,
            sessions,
            transactions,
        })
    }

    /// The session store the authority resolves cookies against.
    pub fn sessions(&self) -> BrowserSessions {
        self.sessions.clone()
    }

    /// The redirect URI to register with the IdP.
    pub fn redirect_uri(&self) -> &url::Url {
        &self.redirect_uri
    }

    async fn begin(&self, return_to: ReturnTo) -> Result<Response, store::StoreError> {
        let random = |_| store::StoreError::Random;
        // The binding cookie is named for this transaction, so tabs signing in at once never overwrite each other.
        let binding = BrowserBinding::generate().map_err(random)?;
        let state = OAuthState::generate().map_err(random)?;
        let nonce = Nonce::generate().map_err(random)?;
        let verifier = CodeVerifier::generate().map_err(random)?;
        let destination = self.provider.authorization_url(
            &self.client_id,
            &self.redirect_uri,
            &state,
            &nonce,
            &verifier.challenge(),
        );
        let pending = PendingSignIn {
            binding_digest: self.binding.digest(&binding),
            verifier,
            nonce,
            return_to,
            expires_at_ms: store::after(TRANSACTION_LIFETIME)?,
        };
        self.transactions.begin(&state, &pending).await?;
        let mut response = see_other(destination.as_str());
        if let Some(cookie) = cookies::set(
            &cookies::transaction_name(&state),
            binding.expose(),
            TRANSACTION_LIFETIME,
        ) {
            response.headers_mut().append(SET_COOKIE, cookie);
        }
        Ok(response)
    }

    async fn complete(
        &self,
        headers: &HeaderMap,
        query: CallbackQuery,
    ) -> Result<(super::secrets::SessionId, ReturnTo), Failure> {
        if query.error.is_some() {
            return Err(Failure::IdpError);
        }
        let (Some(code), Some(state)) = (query.code.filter(|c| !c.is_empty()), query.state) else {
            return Err(Failure::MissingParameters);
        };
        let state = OAuthState::parse(&state).ok_or(Failure::UnknownState)?;
        // Taking the transaction first makes the state single-use even when the browser check fails.
        let pending = self
            .transactions
            .take(&state)
            .await
            .map_err(|_| Failure::Store)?
            .ok_or(Failure::UnknownState)?;
        let binding = cookies::read(headers, &cookies::transaction_name(&state))
            .and_then(BrowserBinding::parse)
            .ok_or(Failure::BrowserMismatch)?;
        if !self.binding.verify(&binding, &pending.binding_digest) {
            return Err(Failure::BrowserMismatch);
        }
        let id_token = self
            .provider
            .exchange(
                &self.http,
                &self.client_id,
                &self.client_secret,
                &self.redirect_uri,
                &code,
                &pending.verifier,
            )
            .await
            .map_err(|_| Failure::Exchange)?;
        let verified = self
            .id_tokens
            .verify(&BearerToken::new(id_token.as_str()), &self.tenant)
            .await
            .map_err(|_| Failure::IdToken)?;
        let claims = id_token
            .split('.')
            .nth(1)
            .and_then(|payload| URL_SAFE_NO_PAD.decode(payload).ok())
            .and_then(|payload| serde_json::from_slice::<IdTokenClaims>(&payload).ok())
            .ok_or(Failure::IdToken)?;
        // The shared verifier checks `iss` and `aud` only when a token carries them, so a token without either is
        // refused here: a session may only come from this issuer's token minted for this client.
        if claims.iss.as_deref() != Some(self.issuer.as_str()) {
            return Err(Failure::Issuer);
        }
        if !claims
            .aud
            .as_ref()
            .is_some_and(|aud| aud.contains(self.client_id.as_str()))
        {
            return Err(Failure::Audience);
        }
        if !claims
            .nonce
            .as_deref()
            .is_some_and(|nonce| pending.nonce.matches(nonce))
        {
            return Err(Failure::Nonce);
        }
        if claims.azp.as_deref().is_some_and(|azp| azp != self.client_id.as_str()) {
            return Err(Failure::AuthorizedParty);
        }
        let identity = SessionIdentity {
            issuer: self.issuer.as_str().to_owned(),
            subject: verified.claims().sub.as_str().to_owned(),
            caller_id: verified.claims().caller_id.as_str().to_owned(),
            display_name: claims.preferred_username.or(claims.email).or(claims.name),
            expires_at_ms: store::after(self.session_lifetime.as_duration()).map_err(|_| Failure::Store)?,
        };
        let session = self.sessions.create(&identity).await.map_err(|_| Failure::Store)?;
        // A new session replaces whatever the browser held before, so a planted cookie cannot survive sign-in.
        if let Some(previous) = cookies::session_id(headers) {
            let refusal = match self.sessions.replace(&previous).await {
                Ok(Replacement::Proceed) => None,
                Ok(Replacement::AlreadyReplaced) => Some(Failure::SignedInElsewhere),
                Ok(Replacement::Raced) | Err(_) => Some(Failure::Store),
            };
            if let Some(failure) = refusal {
                // Failing closed keeps the planted session from outliving the sign-in and a tab that lost to another
                // sign-in from displacing the winner; the new session is withdrawn rather than left live with no
                // cookie pointing at it.
                let _ = self.sessions.revoke(&session).await;
                return Err(failure);
            }
        }
        Ok((session, pending.return_to))
    }
}
