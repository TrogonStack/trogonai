//! An OIDC issuer that serves whole authorization code sign-ins over TLS on loopback, for the one public client of a stack.
use super::*;
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
    response::IntoResponse as _,
    routing::{get, post},
};
use rcgen::{CertifiedKey, KeyPair};
use rsa::{RsaPrivateKey, rand_core::OsRng, traits::PublicKeyParts as _};
use std::{collections::HashMap, net::SocketAddr, sync::Mutex};
use tokio::net::TcpStream;
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
    server::TlsStream,
};

const KEY_ID: &str = "board-stack";
const LIFETIME: u64 = 900;

/// The relying party the issuer knows. It is public, so it proves itself with PKCE alone.
pub(super) struct Registration {
    pub(super) id: &'static str,
    pub(super) redirects: Vec<String>,
}

/// One authorization that the token endpoint may redeem once.
struct Grant {
    redirect: String,
    subject: String,
    nonce: String,
    challenge: String,
}

pub(super) struct BoardIssuer {
    pub(super) issuer: String,
    pub(super) jwks: Value,
    signing: EncodingKey,
    client: Registration,
    grants: Mutex<HashMap<String, Grant>>,
}

struct TlsListener {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            if let Ok((stream, peer)) = self.tcp.accept().await
                && let Ok(stream) = self.acceptor.accept(stream).await
            {
                return (stream, peer);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

impl BoardIssuer {
    pub(super) async fn start(certificate: &CertifiedKey<KeyPair>, client: Registration) -> Arc<Self> {
        trogon_std::tls::install_default_crypto_provider();
        let key = PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der());
        let tls = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.cert.der().clone()], key.into())
            .unwrap();
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let signing = RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
        let issuer = Arc::new(Self {
            issuer: format!("https://{}/oidc", tcp.local_addr().unwrap()),
            jwks: json!({"keys": [{
                "kid": KEY_ID, "kty": "RSA", "alg": "RS256", "use": "sig",
                "n": URL_SAFE_NO_PAD.encode(signing.n().to_bytes_be()),
                "e": URL_SAFE_NO_PAD.encode(signing.e().to_bytes_be()),
            }]}),
            signing: EncodingKey::from_rsa_der(signing.to_pkcs1_der().unwrap().as_bytes()),
            client,
            grants: Mutex::default(),
        });
        let routes = Router::new()
            .route("/oidc/.well-known/openid-configuration", get(metadata))
            .route("/oidc/jwks", get(keys))
            .route("/oidc/authorize", get(authorize))
            .route("/oidc/token", post(token))
            .with_state(issuer.clone());
        let listener = TlsListener {
            tcp,
            acceptor: TlsAcceptor::from(Arc::new(tls)),
        };
        tokio::spawn(async move { axum::serve(listener, routes).await });
        issuer
    }

    /// Each sign-in is its own session at the issuer, so a person who signs in twice holds two session ids.
    fn id_token(&self, grant: &Grant) -> String {
        let now = UNIX_EPOCH.elapsed().unwrap().as_secs();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(KEY_ID.to_owned());
        let claims = json!({
            "iss": self.issuer,
            "sub": grant.subject,
            "aud": self.client.id,
            "azp": self.client.id,
            "nonce": grant.nonce,
            "sid": uuid::Uuid::new_v4().to_string(),
            "preferred_username": grant.subject,
            "iat": now,
            "exp": now + LIFETIME,
        });
        encode(&header, &claims, &self.signing).unwrap()
    }
}

const FIXTURE_ACCOUNTS: [&str; 2] = ["owner.example", "member.example"];

fn refused(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "error": error }))).into_response()
}

fn wants_html(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|part| {
            part.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("text/html")
        })
}

/// The query comes from a validated authorization request with no login hint.
/// Encode values before escaping the separators for a quoted HTML attribute.
fn account_picker(query: &HashMap<String, String>) -> Response {
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(query)
        .finish()
        .replace('&', "&amp;");
    let links = FIXTURE_ACCOUNTS
        .iter()
        .map(|name| format!(r#"<li><a href="/oidc/authorize?{encoded}&amp;login_hint={name}">{name}</a></li>"#))
        .collect::<String>();
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; frame-ancestors 'none'",
            ),
        ],
        axum::response::Html(format!(r#"<!doctype html><title>Sign in</title><ul>{links}</ul>"#)),
    )
        .into_response()
}

async fn metadata(State(issuer): State<Arc<BoardIssuer>>) -> Json<Value> {
    let base = &issuer.issuer;
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "jwks_uri": format!("{base}/jwks"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": ["openid", "profile"],
    }))
}

async fn keys(State(issuer): State<Arc<BoardIssuer>>) -> Json<Value> {
    Json(issuer.jwks.clone())
}

/// Signs in the person `login_hint` names, or offers the Teams fixture accounts when a browser omits it.
async fn authorize(
    State(issuer): State<Arc<BoardIssuer>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let invalid = || refused(StatusCode::BAD_REQUEST, "invalid_request");
    let param = |name: &str| query.get(name).filter(|value| !value.is_empty()).cloned();
    let (Some(client), Some(redirect), Some(state), Some(nonce), Some(challenge)) = (
        param("client_id"),
        param("redirect_uri"),
        param("state"),
        param("nonce"),
        param("code_challenge"),
    ) else {
        return invalid();
    };
    let registered = client == issuer.client.id && issuer.client.redirects.contains(&redirect);
    let openid = param("scope").is_some_and(|scope| scope.split(' ').any(|scope| scope == "openid"));
    if !registered
        || !openid
        || param("response_type").as_deref() != Some("code")
        || param("code_challenge_method").as_deref() != Some("S256")
    {
        return invalid();
    }
    let subject = match query.get("login_hint") {
        Some(hint) if hint.is_empty() => return invalid(),
        Some(subject) => subject.clone(),
        None if wants_html(&headers) => return account_picker(&query),
        None => return invalid(),
    };
    let code = uuid::Uuid::new_v4().to_string();
    let mut location = Url::parse(&redirect).unwrap();
    location
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &state);
    let grant = Grant {
        redirect,
        subject,
        nonce,
        challenge,
    };
    issuer.grants.lock().unwrap().insert(code, grant);
    (StatusCode::FOUND, [(header::LOCATION, String::from(location))]).into_response()
}

/// Redeems a code once, for the registered client and only with the matching PKCE verifier.
async fn token(State(issuer): State<Arc<BoardIssuer>>, headers: HeaderMap, body: String) -> Response {
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
    let grant = form
        .get("code")
        .and_then(|code| issuer.grants.lock().unwrap().remove(code));
    let Some(grant) = grant else {
        return refused(StatusCode::BAD_REQUEST, "invalid_grant");
    };
    let authenticated =
        !headers.contains_key(header::AUTHORIZATION) && form.get("client_id").is_some_and(|id| id == issuer.client.id);
    if !authenticated {
        return refused(StatusCode::UNAUTHORIZED, "invalid_client");
    }
    let verifier = form.get("code_verifier").map(String::as_str).unwrap_or_default();
    if form.get("grant_type").map(String::as_str) != Some("authorization_code")
        || form.get("redirect_uri") != Some(&grant.redirect)
        || URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != grant.challenge
    {
        return refused(StatusCode::BAD_REQUEST, "invalid_grant");
    }
    Json(json!({
        "access_token": uuid::Uuid::new_v4().to_string(),
        "token_type": "Bearer",
        "expires_in": LIFETIME,
        "id_token": issuer.id_token(&grant),
    }))
    .into_response()
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "the parent is included by path in the local stack suite"
    )
)]
#[path = "board_issuer/tests.rs"]
mod tests;
