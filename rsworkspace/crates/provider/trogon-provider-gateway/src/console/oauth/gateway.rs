//! A Console login selects an existing Connections account. Only a local
//! gateway client credential is available here. The broker owns provider OAuth.
use std::{
    num::NonZeroU16,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    body::to_bytes,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::StreamExt;
use opentelemetry::trace::TraceContextExt;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use trogon_identity_types::SubjectPrincipal;
use trogon_model_access::provider_connection::validation::session::oauth::{
    PersonalProtocol, gateway_connection_sha256,
};
use trogonai_harness_contracts::provider::StreamEvent;
use trogonai_harness_host::http::HttpError;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{ConnectionLifecycle, ConsoleError, Profile, Profiles, ProviderConsole, failure, same_origin};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RouteConfig {
    slot: String,
    person: String,
    model: String,
    port: NonZeroU16,
    bearer_file: PathBuf,
}

struct Route {
    owner: SubjectPrincipal,
    slot: String,
    port: NonZeroU16,
    model: String,
    bearer: Zeroizing<String>,
}

#[derive(Default)]
pub(super) struct Routes(Vec<Route>);

impl Routes {
    pub(super) async fn load(configs: Vec<RouteConfig>, profiles: &Profiles) -> Result<Self, ConsoleError> {
        let mut routes = Self::default();
        for cfg in configs {
            let invalid = || ConsoleError::Configuration;
            let owner = SubjectPrincipal::from_tokens("person", &cfg.person).map_err(|_| invalid())?;
            let profile = profiles.select(Some(&cfg.slot)).ok_or_else(invalid)?;
            if !PersonalProtocol::Responses.valid_native_model(&cfg.model)
                || routes.find(&owner, profile).is_some()
                || !cfg.bearer_file.is_absolute()
            {
                return Err(invalid());
            }
            let file = tokio::fs::File::open(&cfg.bearer_file).await.map_err(|_| invalid())?;
            let meta = file.metadata().await.map_err(|_| invalid())?;
            if !meta.is_file() || !(43..=45).contains(&meta.len()) {
                return Err(invalid());
            }
            #[cfg(unix)]
            if std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o077 != 0 {
                return Err(invalid());
            }
            let mut bearer = Zeroizing::new(String::with_capacity(46));
            file.take(46).read_to_string(&mut bearer).await.map_err(|_| invalid())?;
            let len = bearer.trim_end_matches(['\r', '\n']).len();
            bearer.truncate(len);
            let mut decoded = Zeroizing::new([0u8; 32]);
            if bearer.len() != 43 || URL_SAFE_NO_PAD.decode_slice(bearer.as_bytes(), decoded.as_mut()).ok() != Some(32)
            {
                return Err(invalid());
            }
            routes.0.push(Route {
                owner,
                slot: cfg.slot,
                port: cfg.port,
                model: cfg.model,
                bearer,
            });
        }
        Ok(routes)
    }

    fn find(&self, person: &SubjectPrincipal, profile: &Profile) -> Option<&Route> {
        self.0.iter().find(|r| &r.owner == person && r.slot == profile.slot())
    }

    pub(super) fn model(&self, person: &SubjectPrincipal, profile: &Profile) -> Option<&str> {
        self.find(person, profile).map(|route| route.model.as_str())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Submission {
    slot: String,
    connection_id: String,
    revision: String,
    expected_model: String,
    prompt: String,
}

impl Submission {
    fn revision(&self) -> Result<u64, StatusCode> {
        let bad = StatusCode::BAD_REQUEST;
        let revision: u64 = self.revision.parse().map_err(|_| bad)?;
        if revision == 0
            || revision.to_string() != self.revision
            || self.connection_id.is_empty()
            || self.connection_id.len() > 256
            || self.prompt.trim().is_empty()
            || self.prompt.len() > 3072
            || self.prompt.encode_utf16().count() > 2000
        {
            return Err(bad);
        }
        Ok(revision)
    }
}

pub(in crate::console) async fn test_prompt(
    State(app): State<Arc<ProviderConsole>>,
    request: Request,
) -> axum::response::Result<Response> {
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
    let bytes = to_bytes(body, 12 * 1024).await.map_err(|_| StatusCode::BAD_REQUEST)?;
    let form: Submission = serde_urlencoded::from_bytes(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
    let revision = form.revision()?;
    let profile = oauth.profiles.select(Some(&form.slot)).ok_or(StatusCode::BAD_REQUEST)?;
    let route = oauth.gateways.find(person, profile).ok_or(StatusCode::FORBIDDEN)?;
    if form.expected_model != route.model {
        return Err(StatusCode::CONFLICT.into());
    }
    let status = tokio::time::timeout(Duration::from_secs(10), oauth.control.current(person, profile))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(failure)?
        .ok_or(StatusCode::CONFLICT)?;
    if status.lifecycle.as_known() != Some(ConnectionLifecycle::Active)
        || status.resource.connection_id.value != form.connection_id
        || status.stream_revision != revision
    {
        return Err(StatusCode::CONFLICT.into());
    }
    if !session.is_live() {
        return Err(StatusCode::UNAUTHORIZED.into());
    }
    let pin = gateway_connection_sha256(
        &oauth.tenant,
        person.id().as_str(),
        &oauth.project,
        &form.connection_id,
        revision,
        &route.model,
    );
    let result = route.invoke(&pin, &form.prompt).await;
    if !session.is_live() {
        return Err(StatusCode::UNAUTHORIZED.into());
    }
    Ok(result)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Trace<'a> {
    id: String,
    started_at: u128,
    model: &'a str,
    operation: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_status: Option<u16>,
}

#[derive(serde::Serialize)]
struct Answer<'a> {
    model: &'a str,
    text: String,
    trace: &'a Trace<'a>,
}

#[derive(serde::Serialize)]
struct Failure<'a> {
    error: &'static str,
    trace: &'a Trace<'a>,
}

impl Route {
    async fn invoke(&self, pin: &str, prompt: &str) -> Response {
        let started = Instant::now();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let context = tracing::Span::current().context();
        let span = context.span();
        let id = if span.span_context().is_valid() {
            span.span_context().trace_id().to_string()
        } else {
            Uuid::new_v4().simple().to_string()
        };
        let mut trace = Trace {
            id,
            started_at: now,
            model: &self.model,
            operation: "responses",
            duration_ms: None,
            error: None,
            http_status: None,
        };
        let result = self.send(pin, prompt, &mut trace).await;
        trace.duration_ms = Some(started.elapsed().as_millis());
        match result {
            Ok(text) => Json(Answer {
                model: &self.model,
                text,
                trace: &trace,
            })
            .into_response(),
            Err(kind) => {
                trace.error = Some(kind);
                (
                    StatusCode::BAD_GATEWAY,
                    Json(Failure {
                        error: kind,
                        trace: &trace,
                    }),
                )
                    .into_response()
            }
        }
    }

    async fn send(&self, pin: &str, prompt: &str, trace: &mut Trace<'_>) -> Result<String, &'static str> {
        let response = trogon_provider_gateway::llm::send_test_prompt(
            self.port,
            &self.bearer,
            pin,
            Uuid::new_v4(),
            &self.model,
            prompt,
        )
        .await
        .map_err(|_| "incomplete")?;
        trace.http_status = Some(response.status().as_u16());
        match response.status() {
            StatusCode::OK => {}
            StatusCode::TOO_MANY_REQUESTS => return Err("rate-limit"),
            status if status.is_client_error() => return Err("rejected"),
            _ => return Err("unavailable"),
        }
        if !response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
        {
            return Err("invalid");
        }
        let body = response.bytes_stream().map(|chunk| {
            chunk.map_err(|_| HttpError::Transport {
                message: "gateway interrupted".into(),
                possibly_delivered: true,
            })
        });
        let mut events = trogonai_harness_gateway::primary_relay_text_stream(Box::pin(body), &self.model);
        while let Some(event) = events.next().await {
            match event {
                Ok(StreamEvent::Content(_)) => {}
                Ok(StreamEvent::Finished(answer)) => return answer.content.ok_or("incomplete"),
                _ => return Err("incomplete"),
            }
        }
        Err("incomplete")
    }
}
