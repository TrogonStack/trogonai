//! The only simulated OAuth authority in the automated provider check.
use super::*;
use axum::http::StatusCode;
use axum::{
    Form, Json,
    extract::{Query, State},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

type Fields = HashMap<String, String>;

// The OAuth browser suite and the Console acceptance suite share this issuer.
// Only the Console exercises failed refresh attempts.
#[allow(dead_code)]
pub(super) enum RefreshError {
    RateLimited,
    Ambiguous,
    InvalidGrant,
}

struct Refresh {
    current: String,
    failure: Option<RefreshError>,
    defer_next_rotation: bool,
}

pub(super) struct Provider {
    issuer: String,
    signature: Issuer,
    code: String,
    refresh: Mutex<Refresh>,
    request: Mutex<Option<Fields>>,
    exchanges: AtomicUsize,
    refresh_attempts: AtomicUsize,
    registered: AtomicBool,
}

impl Provider {
    pub(super) async fn start() -> (Arc<Self>, ChatGpt, tokio::task::JoinHandle<()>) {
        Self::start_on(0).await
    }

    pub(super) async fn start_on(port: u16) -> (Arc<Self>, ChatGpt, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let provider = Arc::new(Self {
            issuer: format!("http://127.0.0.1:{port}"),
            signature: Issuer::new().await,
            code: uuid::Uuid::new_v4().to_string(),
            refresh: Mutex::new(Refresh {
                current: uuid::Uuid::new_v4().to_string(),
                failure: None,
                defer_next_rotation: false,
            }),
            request: Mutex::new(None),
            exchanges: AtomicUsize::new(0),
            refresh_attempts: AtomicUsize::new(0),
            registered: AtomicBool::new(false),
        });
        let app = Router::new()
            .route("/api/accounts/authorize", get(authorize))
            .route("/api/accounts/oauth/token", post(token))
            .route("/.well-known/jwks.json", get(keys))
            .with_state(provider.clone());
        let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (provider, ChatGpt::loopback(port).unwrap(), handle)
    }

    #[allow(dead_code)]
    pub(super) fn fail_next_refresh(&self, error: RefreshError) {
        assert!(self.refresh.lock().unwrap().failure.replace(error).is_none());
    }

    #[allow(dead_code)]
    pub(super) fn defer_next_rotation(&self) {
        self.refresh.lock().unwrap().defer_next_rotation = true;
    }

    /// Accept one more sign-in, this time by the client the first one registered.
    #[allow(dead_code)]
    pub(super) fn allow_reconnect(&self) {
        assert!(self.request.lock().unwrap().take().is_some());
        self.exchanges.store(0, Ordering::SeqCst);
        self.registered.store(true, Ordering::SeqCst);
    }

    pub(super) fn check(&self, exchanges: usize, refresh_attempts: usize) {
        assert_eq!(self.exchanges.load(Ordering::SeqCst), exchanges);
        assert_eq!(self.refresh_attempts.load(Ordering::SeqCst), refresh_attempts);
    }
}

async fn authorize(State(p): State<Arc<Provider>>, Query(form): Query<Fields>) -> Redirect {
    if p.registered.load(Ordering::SeqCst) {
        assert_eq!(form["client_id"], "registered-client");
        assert!(!form.contains_key("agent_name_hint"));
    } else {
        assert_eq!(form["client_id"], "dynamic_agent_client");
        assert_eq!(form["agent_name_hint"], "TrogonAI Local");
    }
    assert!(form["ext_agent_host_id"].starts_with("urn:uuid:"));
    assert_eq!(form["resource"], "https://api.openai.com/v1");
    assert_eq!(form["code_challenge_method"], "S256");
    assert!(form["scope"].contains("offline_access"));
    let mut target = Url::parse(&form["redirect_uri"]).unwrap();
    assert_eq!(target.host_str(), Some("127.0.0.1"));
    target.query_pairs_mut().extend_pairs([
        ("client_id", "registered-client"),
        ("iss", p.issuer.as_str()),
        ("state", &form["state"]),
        ("code", &p.code),
    ]);
    assert!(p.request.lock().unwrap().replace(form).is_none());
    Redirect::to(target.as_str())
}

async fn keys(State(p): State<Arc<Provider>>) -> Json<Value> {
    Json(signed_login(&p.signature, "unused", "unused").1)
}

async fn token(State(p): State<Arc<Provider>>, Form(form): Form<Fields>) -> Response {
    assert_eq!(form["resource"], "https://api.openai.com/v1");
    assert_eq!(form["client_id"], "registered-client");
    let request = p.request.lock().unwrap();
    let issued = request.as_ref().unwrap();
    let mut refresh = p.refresh.lock().unwrap();
    let mut reply = json!({"token_type":"Bearer", "scope":issued["scope"]});
    if form["grant_type"] == "authorization_code" {
        assert_eq!(p.exchanges.fetch_add(1, Ordering::SeqCst), 0);
        assert!(form["code"] == p.code);
        assert!(form["redirect_uri"] == issued["redirect_uri"]);
        assert!(URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())) == issued["code_challenge"]);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let mut body = claims(&p.issuer, now);
        body["aud"] = json!(form["client_id"]);
        body["nonce"] = json!(issued["nonce"]);
        body["sub"] = json!("verified-provider-subject");
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("test".into());
        let key = EncodingKey::from_rsa_der(p.signature.signing_key.to_pkcs1_der().unwrap().as_bytes());
        reply["id_token"] = json!(encode(&header, &body, &key).unwrap());
        reply["expires_in"] = json!(20);
        reply["access_token"] = json!(uuid::Uuid::new_v4().to_string());
    } else {
        assert_eq!(form["grant_type"], "refresh_token");
        p.refresh_attempts.fetch_add(1, Ordering::SeqCst);
        assert!(form["refresh_token"] == refresh.current);
        if let Some(error) = refresh.failure.take() {
            return match error {
                RefreshError::RateLimited => (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", "60")],
                    Json(json!({"error":"temporarily_unavailable"})),
                )
                    .into_response(),
                RefreshError::Ambiguous => {
                    (StatusCode::UNAUTHORIZED, Json(json!({"error":"unauthorized"}))).into_response()
                }
                RefreshError::InvalidGrant => {
                    (StatusCode::BAD_REQUEST, Json(json!({"error":"invalid_grant"}))).into_response()
                }
            };
        }
        refresh.current = uuid::Uuid::new_v4().to_string();
        reply["expires_in"] = json!(3600);
        if std::mem::take(&mut refresh.defer_next_rotation) {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
            reply["earliest_refresh_at"] = json!(now + 1800);
        }
        reply["access_token"] = json!(rotated_access());
    }
    reply["refresh_token"] = json!(refresh.current);
    Json(reply).into_response()
}
