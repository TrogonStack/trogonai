//! Personal consent runs under an existing Console login. Only the connector
//! cookie and verified principal cross the protected callback handoff.
mod config;
mod control;
mod gateway;
pub(super) use gateway::test_prompt;
mod manual;
mod profiles;

pub(super) use manual::manual_callback;
use profiles::{Profile, Profiles};

use axum::{
    Json,
    body::to_bytes,
    extract::{RawQuery, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::Serialize;
use std::sync::Arc;
use trogon_connector_control::authorization_attempts::{
    callback_gateway::{
        BROWSER_COOKIE_NAME, BrowserBindingKey, BrowserCookie, CallbackIngressReply, StaticXkeyRegistration,
        VerifiedGatewaySession, browser_cookie_max_age,
    },
    callback_transport::TrustedCallbackEdge,
};
use trogon_identity_types::SubjectPrincipal;
use trogonai_proto::connections::{connections::v1alpha1::ConnectionLifecycle, control::v1alpha1::ConnectionStatus};
use url::{Url, form_urlencoded};

use super::{
    ConsoleError, ProviderConsole,
    authentication::{Authenticated, AuthenticationError},
    same_origin,
};

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum EnrollmentIntent {
    Register,
    Reconnect,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EnrollmentRequest {
    slot: String,
    intent: EnrollmentIntent,
}

/// The enrollment service retains the PKCE verifier and callback. The
/// Console supplies an authenticated principal and an opaque session binding.
#[async_trait::async_trait]
pub(super) trait Enrollment: Send + Sync {
    async fn start(
        &self,
        person: &SubjectPrincipal,
        slot: &str,
        intent: EnrollmentIntent,
        binding: [u8; 32],
    ) -> Result<String, StatusCode>;
    async fn finish(&self, person: &SubjectPrincipal, binding: [u8; 32], receipt: &str) -> Result<(), StatusCode>;
}

pub(super) struct Personal {
    pub(super) enrollment: Option<Arc<dyn Enrollment>>,
    tenant: String,
    gateways: gateway::Routes,
    profiles: Profiles,
    project: String,
    redirect: String,
    control: control::Control,
    key: BrowserBindingKey,
    edge: TrustedCallbackEdge<StaticXkeyRegistration>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Account<'a> {
    slot: &'a str,
    accounts: &'a Profiles,
    label: &'a str,
    project: &'a str,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    authorization_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway_model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    connection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
}

fn account<'a>(
    profiles: &'a Profiles,
    profile: &'a Profile,
    project: &'a str,
    status: Option<ConnectionStatus>,
) -> Result<Account<'a>, StatusCode> {
    let mut result = Account {
        label: &profile.label,
        slot: profile.slot(),
        accounts: profiles,
        project,
        state: "available",
        authorization_origin: None,
        gateway_model: None,
        connection_id: None,
        revision: None,
    };
    if let Some(status) = status {
        result.state = match status.lifecycle.as_known() {
            Some(ConnectionLifecycle::Active) => "active",
            Some(ConnectionLifecycle::Pending) => "pending",
            Some(ConnectionLifecycle::ReconnectRequired | ConnectionLifecycle::Degraded) => "reconnect",
            Some(ConnectionLifecycle::Revoked | ConnectionLifecycle::Aborted) => "disconnected",
            _ => return Err(StatusCode::FORBIDDEN),
        };
        if matches!(result.state, "active" | "reconnect") {
            let id = &status.resource.connection_id.value;
            if id.is_empty() || status.stream_revision == 0 {
                return Err(StatusCode::BAD_GATEWAY);
            }
            result.connection_id = Some(id.clone());
            result.revision = Some(status.stream_revision.to_string());
        }
    }
    Ok(result)
}

fn failure(error: control::Error) -> StatusCode {
    match error {
        control::Error::Denied => StatusCode::FORBIDDEN,
        control::Error::Conflict => StatusCode::CONFLICT,
        control::Error::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        control::Error::Invalid => StatusCode::BAD_GATEWAY,
    }
}

struct Selection<'a> {
    profile: &'a Profile,
    existing: Option<(String, u64)>,
}

fn selection<'a>(profiles: &'a Profiles, action: &Action, body: &[u8]) -> Result<Selection<'a>, StatusCode> {
    let mut slot = None;
    let mut id = None;
    let mut revision = None;
    for (key, value) in form_urlencoded::parse(body) {
        match key.as_ref() {
            "slot" if slot.is_none() => slot = Some(value.into_owned()),
            "connectionId" if id.is_none() && !value.is_empty() && value.len() <= 256 => id = Some(value.into_owned()),
            "revision" if revision.is_none() => {
                let number = value.parse::<u64>().map_err(|_| StatusCode::BAD_REQUEST)?;
                if number == 0 || value != number.to_string() {
                    return Err(StatusCode::BAD_REQUEST);
                }
                revision = Some(number);
            }
            _ => return Err(StatusCode::BAD_REQUEST),
        }
    }
    let profile = profiles.select(slot.as_deref()).ok_or(StatusCode::BAD_REQUEST)?;
    let existing = match (action, id, revision) {
        (Action::Reconnect | Action::Disconnect, Some(id), Some(revision)) => Some((id, revision)),
        (Action::Connect | Action::Status | Action::StatusWithOrigin, None, None) => None,
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    Ok(Selection { profile, existing })
}

enum Action {
    Status,
    StatusWithOrigin,
    Connect,
    Reconnect,
    Disconnect,
}

// A browser form cannot set the session header. Remove its equivalent hidden
// field before the existing strict enrollment and profile parsers see the form.
fn consent_form<'a>(
    body: &'a [u8],
    session: &Authenticated<'_>,
) -> Result<std::borrow::Cow<'a, [u8]>, AuthenticationError> {
    let Some(expected) = session.external_tag() else {
        return Ok(std::borrow::Cow::Borrowed(body));
    };
    let mut tags = form_urlencoded::parse(body).filter(|(name, _)| name == "sessionTag");
    let Some((_, tag)) = tags.next() else {
        return Ok(std::borrow::Cow::Borrowed(body));
    };
    if tag != expected || tags.next().is_some() {
        return Err(AuthenticationError::SessionChanged);
    }
    let fields = form_urlencoded::parse(body).filter(|(name, _)| name != "sessionTag");
    let clean = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish();
    Ok(std::borrow::Cow::Owned(clean.into_bytes()))
}

async fn post(app: Arc<ProviderConsole>, request: Request, action: Action) -> axum::response::Result<Response> {
    let (parts, body) = request.into_parts();
    let headers = &parts.headers;
    if !same_origin(headers, &app.origin) {
        return Err(StatusCode::FORBIDDEN.into());
    }
    let session = app.auth.authenticate(headers).await?;
    let person = &session.person;
    let oauth = app.oauth.as_ref().ok_or(StatusCode::NOT_FOUND)?;
    if parts.uri.query().is_some() {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    let raw = to_bytes(body, 2048 + 64).await.map_err(|_| StatusCode::BAD_REQUEST)?;
    let body = if matches!(action, Action::Connect | Action::Reconnect) {
        consent_form(&raw, &session)?
    } else {
        std::borrow::Cow::Borrowed(raw.as_ref())
    };
    if body.len() > 2048 {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    if !raw.is_empty() || matches!(action, Action::Reconnect | Action::Disconnect) {
        let mut types = headers.get_all(header::CONTENT_TYPE).iter();
        if types
            .next()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            != Some("application/x-www-form-urlencoded")
            || types.next().is_some()
        {
            return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE.into());
        }
    }
    if !session.is_live() {
        return Err(StatusCode::UNAUTHORIZED.into());
    }
    let result = tokio::time::timeout(std::time::Duration::from_secs(14), async {
        if let Some(service) = &oauth.enrollment
            && matches!(action, Action::Connect)
        {
            let form: EnrollmentRequest = serde_urlencoded::from_bytes(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
            let profile = oauth.profiles.select(Some(&form.slot)).ok_or(StatusCode::BAD_REQUEST)?;
            let binding = session.binding().ok_or(StatusCode::UNAUTHORIZED)?;
            let location = service.start(person, profile.slot(), form.intent, binding).await?;
            let mut response = Redirect::to(&location).into_response();
            if let Some(value) = response.headers_mut().get_mut(header::LOCATION) {
                value.set_sensitive(true);
            }
            return Ok(response);
        }
        let selected = selection(&oauth.profiles, &action, &body)?;
        oauth.perform(person, action, selected).await
    })
    .await;
    if !session.is_live() {
        return Err(StatusCode::UNAUTHORIZED.into());
    }
    Ok(result.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??)
}

fn valid_return(url: &Url, expected: &str) -> bool {
    url.query_pairs()
        .filter(|(key, _)| key == "redirect_uri")
        .map(|(_, value)| value)
        .eq([expected])
}

impl Personal {
    async fn perform(
        &self,
        person: &SubjectPrincipal,
        action: Action,
        selected: Selection<'_>,
    ) -> Result<Response, StatusCode> {
        let Selection { profile, existing } = selected;
        match action {
            Action::Status | Action::StatusWithOrigin => {
                let status = self.control.current(person, profile).await.map_err(failure)?;
                let mut view = account(&self.profiles, profile, &self.project, status)?;
                if matches!(action, Action::StatusWithOrigin) {
                    view.authorization_origin = Some(self.control.authorization_origin(profile).map_err(failure)?);
                    if view.state == "active" {
                        view.gateway_model = self.gateways.model(person, profile);
                    }
                }
                Ok(Json(view).into_response())
            }
            Action::Disconnect => {
                let (id, revision) = existing.ok_or(StatusCode::BAD_REQUEST)?;
                self.control
                    .disconnect(person, profile, &id, revision)
                    .await
                    .map_err(failure)?;
                Ok(StatusCode::NO_CONTENT.into_response())
            }
            Action::Connect | Action::Reconnect => {
                let cookie = BrowserCookie::generate().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                let digest = self.key.digest(cookie.value());
                let existing = existing.as_ref().map(|(id, revision)| (id.as_str(), *revision));
                let started = self
                    .control
                    .begin(person, profile, existing, digest)
                    .await
                    .map_err(failure)?;
                if existing.is_some_and(|(id, _)| id != started.connection_id)
                    || !valid_return(&started.authorization_url, &self.redirect)
                {
                    return Err(StatusCode::BAD_GATEWAY);
                }
                let mut value = HeaderValue::from_str(&cookie.set_cookie(browser_cookie_max_age()))
                    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                value.set_sensitive(true);
                let mut response = Redirect::to(started.authorization_url.as_str()).into_response();
                response.headers_mut().insert(header::SET_COOKIE, value);
                if let Some(location) = response.headers_mut().get_mut(header::LOCATION) {
                    location.set_sensitive(true);
                }
                Ok(response)
            }
        }
    }
}

pub(super) async fn status(
    State(app): State<Arc<ProviderConsole>>,
    request: Request,
) -> axum::response::Result<Response> {
    // Older clients reject unknown response fields and send the default Accept: */*.
    let accept = request.headers().get_all(header::ACCEPT);
    let action = if accept.iter().eq(["application/json"]) {
        Action::StatusWithOrigin
    } else {
        Action::Status
    };
    post(app, request, action).await
}
pub(super) async fn connect(
    State(app): State<Arc<ProviderConsole>>,
    request: Request,
) -> axum::response::Result<Response> {
    post(app, request, Action::Connect).await
}
pub(super) async fn reconnect(
    State(app): State<Arc<ProviderConsole>>,
    request: Request,
) -> axum::response::Result<Response> {
    post(app, request, Action::Reconnect).await
}
pub(super) async fn disconnect(
    State(app): State<Arc<ProviderConsole>>,
    request: Request,
) -> axum::response::Result<Response> {
    post(app, request, Action::Disconnect).await
}

fn connector_cookie(headers: &HeaderMap) -> Option<String> {
    let mut found = None;
    for header in headers.get_all(header::COOKIE) {
        for pair in header.to_str().ok()?.split(';') {
            let (name, _) = pair.trim().split_once('=')?;
            if name.trim() == BROWSER_COOKIE_NAME {
                if found.is_some() || name != BROWSER_COOKIE_NAME {
                    return None;
                }
                let cookie = BrowserCookie::from_cookie_header(pair)?;
                found = Some(format!("{BROWSER_COOKIE_NAME}={}", cookie.value()));
            }
        }
    }
    found
}

// Providers share a redirect URI. With multiple issuers, require RFC 9207
// so Connections can match the response to the issuer pinned at consent.
fn callback_issuer_present(query: &str) -> bool {
    trogon_connector_control::authorization_attempts::callback_gateway::CallbackQuery::parse(query)
        .is_ok_and(|fields| fields.response_issuer.is_some())
}

pub(super) async fn callback(
    State(app): State<Arc<ProviderConsole>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> axum::response::Result<Redirect> {
    let session = app
        .auth
        .authenticate(&headers)
        .await
        .map_err(AuthenticationError::callback_response)?;
    Ok(finish_callback(&app, &headers, query, &session).await?)
}

async fn finish_callback(
    app: &ProviderConsole,
    headers: &HeaderMap,
    query: Option<String>,
    identity: &Authenticated<'_>,
) -> Result<Redirect, StatusCode> {
    let neutral = StatusCode::BAD_REQUEST;
    if !identity.is_live() {
        return Err(neutral);
    }
    let person = &identity.person;
    let oauth = app.oauth.as_ref().ok_or(neutral)?;
    if let Some(service) = &oauth.enrollment {
        let receipt = query
            .as_deref()
            .and_then(|q| q.strip_prefix("receipt="))
            .ok_or(neutral)?;
        let binding = identity.binding().ok_or(neutral)?;
        tokio::time::timeout(
            std::time::Duration::from_secs(60),
            service.finish(person, binding, receipt),
        )
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
        if !identity.is_live() {
            return Err(neutral);
        }
        return Ok(Redirect::to("/provider-settings?oauth=returned"));
    }
    let session = VerifiedGatewaySession::from_verified_session(&oauth.tenant, person.principal_id().as_str())
        .map_err(|_| neutral)?;
    let cookie = connector_cookie(headers).ok_or(neutral)?;
    let query = query.ok_or(neutral)?;
    if oauth.control.multiple_providers() && !callback_issuer_present(&query) {
        return Err(neutral);
    }
    let reply = oauth
        .edge
        .deliver(session, Some(cookie), query)
        .await
        .map_err(|_| neutral)?;
    let CallbackIngressReply::Claimed(claim) = reply else {
        return Err(neutral);
    };
    let profile = tokio::time::timeout(
        std::time::Duration::from_secs(14),
        oauth
            .control
            .returned_profile(person, &oauth.profiles, &claim.connection_id.value),
    )
    .await
    .map_err(|_| neutral)?
    .map_err(|_| neutral)?;
    if !identity.is_live() {
        return Err(neutral);
    }
    Ok(Redirect::to(&profile.return_path()))
}

#[cfg(test)]
pub(super) mod tests;
