use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};

use a2a_auth_callout::{AudienceAccount, CallerId, credentials::oidc::OidcIssuerUrl, jwt::ExternalSubject};
use axum::{
    Router,
    extract::{ConnectInfo, Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};
use http::{
    HeaderMap, Method, StatusCode,
    header::{AUTHORIZATION, COOKIE, SET_COOKIE},
};
use serde::Deserialize;

use super::{
    BrowserSessions, PublicUrl, SessionIdentity, SessionLifetime,
    constants::{DEFAULT_RETURN_TO, SESSION_COOKIE, SESSION_PATH},
    cookies, store, web,
};

#[cfg(test)]
mod tests;

pub struct TailscaleSignIn {
    public_url: PublicUrl,
    local_api: reqwest::Client,
    issuer: OidcIssuerUrl,
    tenant: AudienceAccount,
    sessions: OnceLock<BrowserSessions>,
    lifetime: Duration,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WhoIs {
    node: Node,
    user_profile: UserProfile,
}

#[derive(Deserialize)]
struct Node {
    #[serde(rename = "User")]
    user: u64,
    #[serde(rename = "Tags")]
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct UserProfile {
    #[serde(rename = "ID")]
    id: u64,
    #[serde(rename = "LoginName")]
    login: String,
}

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    (values.next().is_none() && !value.is_empty()).then_some(value)
}

fn tailnet(origin: &str) -> Option<&str> {
    let (node, suffix) = origin
        .strip_prefix("https://")?
        .strip_suffix(".ts.net")?
        .split_once('.')?;
    (!node.is_empty() && !suffix.is_empty() && !suffix.contains('.')).then_some(suffix)
}

impl TailscaleSignIn {
    pub fn prepare(
        public_url: PublicUrl,
        socket: PathBuf,
        session_lifetime: SessionLifetime,
        issuer: &str,
        tenant: &str,
    ) -> anyhow::Result<Self> {
        let issuer = OidcIssuerUrl::parse(issuer)?;
        let issuer_url = PublicUrl::parse(issuer.as_str())?;
        anyhow::ensure!(
            issuer_url.origin() == issuer.as_str()
                && tailnet(public_url.origin()).is_some_and(|suffix| Some(suffix) == tailnet(issuer_url.origin()))
                && public_url.origin() != issuer.as_str(),
            "Board and tsidp must belong to the same tailnet"
        );
        let local_api = reqwest::Client::builder()
            .no_proxy()
            .unix_socket(socket)
            .timeout(Duration::from_secs(3))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            public_url,
            local_api,
            issuer,
            tenant: AudienceAccount::try_new(tenant)?,
            sessions: OnceLock::new(),
            lifetime: session_lifetime.as_duration(),
        })
    }

    pub(super) async fn connect(&self, jetstream: &async_nats::jetstream::Context) -> anyhow::Result<()> {
        // Use a distinct issuer so an OIDC gateway never accepts a proxy session.
        let sessions = BrowserSessions::open(jetstream, self.public_url.origin(), self.tenant.as_str()).await?;
        let _ = self.sessions.set(sessions);
        Ok(())
    }

    pub(crate) fn sessions(&self) -> Option<&BrowserSessions> {
        self.sessions.get()
    }

    pub(super) fn mount(self: Arc<Self>, router: Router) -> Router {
        router
            .route(
                SESSION_PATH,
                get(session)
                    .head(|| async { StatusCode::METHOD_NOT_ALLOWED })
                    .with_state(self.clone()),
            )
            .layer(middleware::from_fn_with_state(self, enforce_tailnet))
            .route("/healthz", get(|| async { StatusCode::OK }))
    }

    async fn identity(&self, headers: &HeaderMap) -> Result<SessionIdentity, StatusCode> {
        let login = single(headers, "tailscale-user-login").ok_or(StatusCode::FORBIDDEN)?;
        let address = single(headers, "x-forwarded-for")
            .and_then(|value| value.parse::<IpAddr>().ok())
            .ok_or(StatusCode::FORBIDDEN)?;
        let response = self
            .local_api
            .get("http://local-tailscaled.sock/localapi/v0/whois")
            .query(&[("addr", address.to_string())])
            .send()
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if response.status() != StatusCode::OK {
            return Err(StatusCode::FORBIDDEN);
        }
        let who = response
            .json::<WhoIs>()
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if who.node.user == 0
            || who.node.user != who.user_profile.id
            || who.node.tags.is_some_and(|tags| !tags.is_empty())
            || who.user_profile.login != login
        {
            return Err(StatusCode::FORBIDDEN);
        }
        // tsidp issues n.User().String() as the ID token subject (server/token.go, tailcfg.UserID.String).
        let subject = ExternalSubject::new(format!("userid:{}", who.node.user)).map_err(|_| StatusCode::FORBIDDEN)?;
        let caller =
            CallerId::for_oidc_subject(&self.issuer, &subject, &self.tenant).map_err(|_| StatusCode::FORBIDDEN)?;
        Ok(SessionIdentity {
            issuer: self.public_url.origin().to_owned(),
            subject: subject.as_str().to_owned(),
            caller_id: caller.as_str().to_owned(),
            display_name: Some(login.to_owned()),
            expires_at_ms: store::after(self.lifetime).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        })
    }

    async fn current(
        &self,
        headers: &HeaderMap,
        identity: &SessionIdentity,
    ) -> Result<Option<(super::SessionId, u64)>, StatusCode> {
        let Some(id) = cookies::session_id(headers) else {
            return Ok(None);
        };
        let current = self
            .sessions()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
            .resolve(&id)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        Ok(current
            .filter(|session| session.caller_id == identity.caller_id && session.subject == identity.subject)
            .map(|session| (id, session.expires_at_ms)))
    }
}

async fn enforce_tailnet(
    State(sign_in): State<Arc<TailscaleSignIn>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let headers = request.headers();
    if !peer.ip().is_loopback()
        || headers.contains_key("tailscale-funnel-request")
        || single(headers, "x-forwarded-proto") != Some("https")
        || single(headers, "x-forwarded-host") != sign_in.public_url.origin().strip_prefix("https://")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if headers.contains_key(AUTHORIZATION) {
        if request.uri().path() == SESSION_PATH {
            return Err(StatusCode::FORBIDDEN);
        }
        request.headers_mut().remove(COOKIE);
        return Ok(next.run(request).await);
    }
    if !matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS)
        && !web::same_origin(headers, &sign_in.public_url)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let identity = sign_in.identity(headers).await?;
    if sign_in.sessions().is_none() && (request.uri().path() == SESSION_PATH || cookies::has_session(headers)) {
        return Ok(web::unavailable());
    }
    if request.uri().path() == SESSION_PATH {
        request.extensions_mut().insert(identity);
    } else if request.uri().path() == "/" && request.method() == Method::GET {
        return Ok(Redirect::to(DEFAULT_RETURN_TO).into_response());
    } else if cookies::has_session(headers) && sign_in.current(headers, &identity).await?.is_none() {
        request.headers_mut().remove(COOKIE);
    }
    Ok(next.run(request).await)
}

async fn session(
    State(sign_in): State<Arc<TailscaleSignIn>>,
    axum::Extension(identity): axum::Extension<SessionIdentity>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    if single(&headers, "sec-fetch-site") != Some("same-origin") {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Some((id, expires_at_ms)) = sign_in.current(&headers, &identity).await? {
        let session = SessionIdentity {
            expires_at_ms,
            ..identity
        };
        return Ok(web::session_response(&id, session, true));
    }
    let id = sign_in
        .sessions()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
        .create(&identity)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let cookie = cookies::set(SESSION_COOKIE, id.as_str(), sign_in.lifetime).ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let mut response = web::session_response(&id, identity, true);
    response.headers_mut().insert(SET_COOKIE, cookie);
    Ok(response)
}
