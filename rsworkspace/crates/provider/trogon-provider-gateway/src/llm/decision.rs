//! Opt-in receipts for one authenticated, fully consumed Responses stream.
mod completion;
mod constants;

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ed25519_dalek::{Signer, SigningKey};
use futures_util::TryStreamExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use trogon_model_access::provider_connection::{
    session_rpc::{CaptureDecision, DecisionRequest},
    validation::session::oauth::{PersonalProtocol, gateway_connection_sha256},
};

use super::{Settings, SettingsError, load_policy, read_seed, telemetry::BufferedStream};

pub(super) async fn signer(
    settings: &Settings,
    confirmation: &[u8; 32],
) -> Result<Option<Arc<SigningKey>>, SettingsError> {
    let Some(path) = &settings.decision_seed_file else {
        return Ok(None);
    };
    let seed = read_seed(path).await?;
    if settings.account.protocol != PersonalProtocol::Responses || &*seed == confirmation {
        return Err(SettingsError::Policy);
    }
    Ok(Some(Arc::new(SigningKey::from_bytes(&seed))))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DecisionInfo {
    public_key: String,
    connection_sha256: String,
}

/// Read the public pins locally, independently of the evidence being verified.
pub async fn decision_info(path: &Path) -> Result<serde_json::Value, SettingsError> {
    let settings: Settings = load_policy(path).await?;
    let confirmation = read_seed(&settings.confirmation_seed_file).await?;
    let key = signer(&settings, &confirmation).await?.ok_or(SettingsError::Policy)?;
    let account = settings.account;
    let pin = gateway_connection_sha256(
        &settings.tenant_account,
        &settings.person,
        &account.project,
        &account.connection,
        account.revision,
        &account.model,
    );
    serde_json::to_value(DecisionInfo {
        public_key: URL_SAFE_NO_PAD.encode(key.verifying_key().as_bytes()),
        connection_sha256: pin,
    })
    .map_err(|_| SettingsError::Serve)
}

pub(super) fn install(router: Router, key: Option<Arc<SigningKey>>) -> Router {
    match key {
        Some(key) => router.layer(middleware::from_fn_with_state(key, witness)),
        None => router,
    }
}

async fn witness(State(key): State<Arc<SigningKey>>, mut request: Request, next: Next) -> Response {
    if request.uri().path() != "/v1/responses" || !request.headers().contains_key(CaptureDecision::HEADER) {
        return next.run(request).await;
    }
    let mut observer = BufferedStream::new(&request);
    request.extensions_mut().insert(CaptureDecision);
    let mut response = next.run(request).await;
    if !response.status().is_success() {
        return response;
    }
    // Only the authenticated native route can supply this extension. It also
    // checks the grant again at EOF, even after a provider completion event.
    let failure = || (StatusCode::BAD_GATEWAY, constants::PRIVATE).into_response();
    let Some(admitted) = response.extensions_mut().remove::<DecisionRequest>() else {
        return failure();
    };
    let (parts, body) = response.into_parts();
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    let complete = loop {
        match stream.try_next().await {
            Ok(Some(chunk)) if chunk.len() <= constants::MAX_STREAM_BYTES - bytes.len() => {
                observer.push(&chunk);
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break true,
            _ => break false,
        }
    };
    let mut reply = if complete && let Some(answer) = completion::completed(&bytes).await {
        match issue(&key, &admitted, &answer) {
            Some(evidence) => (constants::PRIVATE, Json(evidence)).into_response(),
            None => (StatusCode::INTERNAL_SERVER_ERROR, constants::PRIVATE).into_response(),
        }
    } else {
        failure()
    };
    *reply.extensions_mut() = parts.extensions;
    reply
        .headers_mut()
        .insert("x-trogonai-upstream", axum::http::HeaderValue::from_static("1"));
    observer.finish(&mut reply, complete);
    reply
}

#[derive(Serialize)]
struct Evidence<'a> {
    bundle: Bundle<'a>,
    receipt: Receipt,
}

#[derive(Serialize)]
struct Bundle<'a> {
    request: &'a str,
    output: &'a str,
}

#[derive(Serialize)]
struct Receipt {
    statement: String,
    signature: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Statement<'a> {
    r#type: &'static str,
    tenant: &'a str,
    person: &'a str,
    request_id: String,
    connection_sha256: &'a str,
    provider: &'static str,
    model: &'a str,
    response_model: &'a str,
    response_id: &'a str,
    issued_at: u64,
    request_sha256: String,
    output_sha256: String,
}

fn issue<'a>(
    key: &SigningKey,
    admitted: &'a DecisionRequest,
    answer: &'a completion::Completion,
) -> Option<Evidence<'a>> {
    let bundle = Bundle {
        request: std::str::from_utf8(admitted.body()).ok()?,
        output: &answer.output,
    };
    let statement = serde_json::to_string(&Statement {
        r#type: "trogonai.decision.gateway.v1",
        tenant: admitted.tenant(),
        person: admitted.person(),
        request_id: admitted.request_id().to_string(),
        connection_sha256: admitted.connection_sha256(),
        provider: "openai",
        model: admitted.model(),
        response_model: &answer.model,
        response_id: &answer.id,
        issued_at: SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs(),
        request_sha256: hex::encode(Sha256::digest(bundle.request)),
        output_sha256: hex::encode(Sha256::digest(bundle.output)),
    })
    .ok()?;
    let signature = URL_SAFE_NO_PAD.encode(key.sign(statement.as_bytes()).to_bytes());
    Some(Evidence {
        bundle,
        receipt: Receipt { statement, signature },
    })
}
