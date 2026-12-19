//! The incoming socket proves a confidential hop. Only a verified workload
//! identity and live permission can authorize use of a stored connection.
use super::*;
use axum::extract::{ConnectInfo, connect_info::Connected};
use axum::http::Method;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use storage::Storage;
use trogon_model_access::provider_connection::{
    session_rpc::native_responses_model, validation::session::oauth::PersonalProtocol,
};
use uuid::Uuid;

use trogon_workload_identity::ConfidentialHop;

#[derive(Clone)]
pub struct Peer(Option<ConfidentialHop>);

impl Connected<axum::serve::IncomingStream<'_, UnixListener>> for Peer {
    fn connect_info(stream: axum::serve::IncomingStream<'_, UnixListener>) -> Self {
        Self(ConfidentialHop::unix_socket(stream.io()).ok())
    }
}

pub enum Access {
    Models,
    Responses(String),
    Both(String),
}

impl Access {
    fn parse(access: &str, model: Option<&str>) -> Result<Self, Code> {
        match (access, model) {
            ("models", None) => Ok(Self::Models),
            ("responses", Some(m)) if PersonalProtocol::Responses.valid_native_model(m) => {
                Ok(Self::Responses(m.into()))
            }
            ("both", Some(m)) if PersonalProtocol::Responses.valid_native_model(m) => Ok(Self::Both(m.into())),
            _ => Err(constants::BAD),
        }
    }
}

// Claim once across executor rotations and container restarts. Never store
// prompts or responses, including when delivery is uncertain.
pub async fn claim(storage: &Storage, caller: &identity::Caller, connection: &str, key: Uuid) -> Result<(), Code> {
    let name = format!("agent.{}.{}.{}", caller.agent(), connection, key);
    storage
        .claims
        .create(name, bytes::Bytes::from_static(b"claimed"))
        .await
        .map(|_| ())
        .map_err(|e| match e.kind() {
            jetstream::kv::CreateErrorKind::AlreadyExists => Code::CONFLICT,
            _ => constants::DOWN,
        })
}

pub enum Operation {
    Models,
    Responses {
        model: String,
        body: bytes::Bytes,
        key: Uuid,
    },
}

impl Operation {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Models => "models",
            Self::Responses { .. } => "responses",
        }
    }

    fn parse(method: &Method, uri: &Uri, headers: &HeaderMap, body: bytes::Bytes) -> Result<Self, Code> {
        if uri.query().is_some()
            || uri.authority().is_some()
            || headers.contains_key(header::COOKIE)
            || headers.contains_key(header::AUTHORIZATION)
            || headers.contains_key(header::CONTENT_ENCODING)
            || headers.keys().any(|k| k.as_str().starts_with("x-trogonai-"))
        {
            return Err(constants::BAD);
        }
        let single = |key: &'static str| {
            let mut all = headers.get_all(key).iter();
            let value = all.next().ok_or(constants::BAD)?.to_str().map_err(|_| constants::BAD)?;
            if all.next().is_some() {
                return Err(constants::BAD);
            }
            Ok(value)
        };
        match (method, uri.path()) {
            (&Method::GET, "/v1/models") if body.is_empty() => Ok(Self::Models),
            (&Method::POST, "/v1/responses") => {
                if !single("content-type")?.eq_ignore_ascii_case("application/json") {
                    return Err(constants::BAD);
                }
                let id = single("idempotency-key")?;
                let key = Uuid::parse_str(id).map_err(|_| constants::BAD)?;
                if key.is_nil() || key.to_string() != id {
                    return Err(constants::BAD);
                }
                let model = native_responses_model(&body).ok_or(constants::BAD)?;
                Ok(Self::Responses { model, body, key })
            }
            _ => Err(Code::NOT_FOUND),
        }
    }
}

pub async fn configure(State(host): State<Arc<Host>>, body: bytes::Bytes) -> Result<Code, Code> {
    let form = Form::parse(&body)?;
    form.only(&["agent", "slot", "access", "model"])?;
    let agent = form.get("agent").ok_or(constants::BAD)?;
    let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
    let _policy = storage.policy.write().await;
    if form.get("access") == Some("off") {
        form.only(&["agent", "access"])?;
        Box::pin(storage.permissions.configure(&host, agent, None)).await?;
    } else {
        let index = owner::slot(&form)?;
        let access = Access::parse(form.get("access").ok_or(constants::BAD)?, form.get("model"))?;
        let slot = host.plans[index].lock().await;
        let (id, deployment) = slot.pin(&host, index).await?;
        Box::pin(
            storage
                .permissions
                .configure(&host, agent, Some((index, id, deployment, access))),
        )
        .await?;
    }
    Ok(Code::NO_CONTENT)
}

async fn handle(
    State(host): State<Arc<Host>>,
    ConnectInfo(peer): ConnectInfo<Peer>,
    method: Method,
    uri: Uri,
    mut headers: HeaderMap,
    body: bytes::Bytes,
) -> Reply {
    let storage = host.storage.as_ref().ok_or(constants::DOWN)?;
    let authentication = trogon_provider_gateway::llm::telemetry::Stage::Authenticate.start();
    let identity = peer
        .0
        .ok_or(Code::UNAUTHORIZED)
        .and_then(|hop| storage.identities.authenticate(&mut headers, &hop));
    authentication.complete(identity.is_ok());
    let caller = match identity {
        Ok(caller) => caller,
        Err(code) => {
            let _ = storage.audit.decision(None, "authenticate", None).await;
            return Err(code);
        }
    };
    let request = Operation::parse(&method, &uri, &headers, body)?;
    let _policy = storage.policy.read().await;
    let target = async {
        let id = storage.permissions.target(&caller).await?;
        let index = durable::slot_for(storage, &id).await?;
        Ok::<_, Code>((id, index))
    }
    .await;
    let (id, index) = match target {
        Ok(target) => target,
        Err(code) => {
            trogon_provider_gateway::llm::telemetry::Stage::Authorize
                .start()
                .complete(false);
            let _ = storage.audit.decision(Some(&caller), request.name(), None).await;
            return Err(code);
        }
    };
    let mut plan = host.plans[index].lock().await;
    Box::pin(plan.service_call(&host, index, &caller, &id, request)).await
}

pub async fn listen() -> std::io::Result<(UnixListener, PathBuf)> {
    let dir = Path::new("/run/trogonai-services");
    let meta = dir.symlink_metadata()?;
    let process = std::fs::metadata("/proc/self")?;
    if !meta.is_dir()
        || meta.uid() != process.uid()
        || meta.gid() != process.gid()
        || meta.permissions().mode() & 0o777 != 0o750
    {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    let (socket, path) = super::bind_socket(dir.join("gateway.sock")).await?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660))?;
    Ok((socket, path))
}

pub fn router(host: &Arc<Host>) -> Router {
    Router::new()
        .fallback(handle)
        .layer(DefaultBodyLimit::max(
            trogon_connector_relay::TransportLimits::platform().max_request_content,
        ))
        .with_state(host.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn prompt() -> (HeaderMap, Bytes) {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        headers.insert("idempotency-key", Uuid::new_v4().to_string().parse().unwrap());
        let body = Bytes::from_static(br#"{ "stream":true, "model":"gpt-6", "input":"demo", "future":1.00 }"#);
        (headers, body)
    }

    fn parse(headers: &HeaderMap, body: Bytes) -> Result<Operation, Code> {
        Operation::parse(&Method::POST, &Uri::from_static("/v1/responses"), headers, body)
    }

    #[test]
    fn native_request_retains_exact_body_and_request_id() {
        let (headers, bytes) = prompt();
        let request = parse(&headers, bytes.clone()).unwrap();
        let Operation::Responses { body, key, .. } = &request else {
            panic!("expected streaming request");
        };
        assert_eq!(body, &bytes);
        assert_eq!(key.to_string(), headers["idempotency-key"]);
    }

    #[test]
    fn only_explicit_permissions_are_assignable() {
        for (scope, model) in [
            ("models", Some("gpt-6")),
            ("both", None),
            ("responses", None),
            ("responses", Some("")),
            ("admin", None),
        ] {
            assert!(Access::parse(scope, model).is_err());
        }
    }

    #[test]
    fn service_requests_cannot_supply_browser_identity_or_choose_another_account() {
        let (headers, bytes) = prompt();
        for name in ["cookie", "authorization", "x-trogonai-connection", "content-encoding"] {
            let mut extra = headers.clone();
            extra.insert(name, "invalid".parse().unwrap());
            assert!(matches!(parse(&extra, bytes.clone()), Err(constants::BAD)));
        }
        for path in ["/v1/models?slot=work", "https://other.invalid/v1/models"] {
            assert!(matches!(
                Operation::parse(&Method::GET, &path.parse().unwrap(), &HeaderMap::new(), Bytes::new()),
                Err(constants::BAD)
            ));
        }
    }

    #[test]
    fn inference_requires_a_single_canonical_request_id_and_content_type() {
        let (headers, bytes) = prompt();
        for name in ["idempotency-key", "content-type"] {
            let mut invalid = headers.clone();
            invalid.append(name, headers[name].clone());
            assert!(matches!(parse(&invalid, bytes.clone()), Err(constants::BAD)));
            invalid.remove(name);
            assert!(matches!(parse(&invalid, bytes.clone()), Err(constants::BAD)));
        }
        for id in [
            Uuid::nil().to_string(),
            Uuid::new_v4().simple().to_string(),
            "invalid".into(),
        ] {
            let mut invalid = headers.clone();
            invalid.insert("idempotency-key", id.parse().unwrap());
            assert!(matches!(parse(&invalid, bytes.clone()), Err(constants::BAD)));
        }
    }
}
