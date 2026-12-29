use std::net::Ipv4Addr;
use std::sync::{Arc, LazyLock};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use nkeys::KeyPair;
use rand_core::OsRng;
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::header;
use sha2::Digest as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use trogon_provider_gateway::console_identity::{ConsoleIdentity, OidcError};
use trogon_secrets_client::TenantAccount;

pub(super) const CONSOLE: &str = "https://console.example";
pub(super) const CLIENT: &str = "console";
const PROVIDER: &str = "127.0.0.1";

pub(super) fn claims(issuer: &str, now: u64) -> Value {
    json!({
        "iss": issuer,
        "aud": CLIENT,
        "sub": "person.example",
        "nonce": "browser-nonce",
        "iat": now,
        "exp": now + 600
    })
}

pub(super) struct Issuer {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    pub(super) ca: String,
    pub(super) issuer: String,
    pub(super) signing_key: LazyLock<RsaPrivateKey>,
    pub(super) key_id: &'static str,
}

pub(super) fn new_signing_key() -> LazyLock<RsaPrivateKey> {
    LazyLock::new(|| RsaPrivateKey::new(&mut OsRng, 2048).unwrap())
}

impl Issuer {
    pub(super) async fn new() -> Self {
        trogon_std::tls::install_default_crypto_provider();
        let certified = rcgen::generate_simple_self_signed(vec![PROVIDER.to_owned()]).unwrap();
        let key = PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
        let tls = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![certified.cert.der().clone()], key.into())
            .unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        Self {
            listener,
            acceptor: TlsAcceptor::from(Arc::new(tls)),
            ca: certified.cert.pem(),
            issuer: format!("https://{PROVIDER}:{}/oidc", addr.port()),
            signing_key: new_signing_key(),
            key_id: "test",
        }
    }

    pub(super) fn metadata(&self) -> Value {
        json!({
            "issuer": self.issuer,
            "authorization_endpoint": format!("{}/authorize", self.issuer),
            "token_endpoint": format!("{}/token", self.issuer),
            "jwks_uri": format!("{}/jwks", self.issuer),
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
        })
    }

    pub(super) async fn accept_tls(&self) -> std::io::Result<tokio_rustls::server::TlsStream<tokio::net::TcpStream>> {
        let (stream, _) = tokio::time::timeout(Duration::from_secs(10), self.listener.accept())
            .await
            .expect("issuer request deadline")
            .unwrap();
        self.acceptor.accept(stream).await
    }

    pub(super) async fn respond(&self, target: &str, status: &str, payload: Value) -> Vec<u8> {
        let mut socket = BufReader::new(self.accept_tls().await.expect("issuer TLS handshake failed"));
        let mut line = String::new();
        socket.read_line(&mut line).await.unwrap();
        assert!(line.starts_with(&format!("{target} HTTP/1.1")));
        let mut length = 0;
        loop {
            line.clear();
            assert!(socket.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            let name = line.to_ascii_lowercase();
            assert!(!name.starts_with("authorization:"));
            if let Some(size) = name.strip_prefix("content-length:") {
                length = size.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        socket.read_exact(&mut body).await.unwrap();
        let content = serde_json::to_vec(&payload).unwrap();
        let headers = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            content.len()
        );
        socket.write_all(headers.as_bytes()).await.unwrap();
        socket.write_all(&content).await.unwrap();
        socket.shutdown().await.unwrap();
        body
    }

    /// Answers the requests of one login until it completes, and returns its token request.
    pub(super) async fn answer_login<T>(
        &self,
        login: impl Future<Output = T>,
        id_token: &str,
        jwks: Value,
    ) -> (T, Vec<u8>) {
        let (pending, completed) = oneshot::channel::<()>();
        tokio::join!(
            async {
                let result = login.await;
                drop(pending);
                result
            },
            async {
                let tokens = json!({"access_token": "unused", "token_type": "Bearer", "id_token": id_token});
                let body = self.respond("POST /oidc/token", "200 OK", tokens).await;
                // A login can finish with cached keys or fetch a new set after rotation.
                tokio::select! {
                    _ = self.respond("GET /oidc/jwks", "200 OK", jwks) => {}
                    _ = completed => {}
                }
                body
            }
        )
    }

    pub(super) async fn operator(
        &self,
        tenant: &TenantAccount,
        subject: &str,
    ) -> (ConsoleIdentity, axum::http::HeaderMap) {
        let (result, _) = tokio::join!(
            ConsoleIdentity::discover(&self.issuer, CLIENT, CONSOLE, tenant, subject, Some(self.ca.as_bytes())),
            self.respond("GET /oidc/.well-known/openid-configuration", "200 OK", self.metadata()),
        );
        let console = result.unwrap();
        let cookie = exchange(&console, self, None, "openid", |nonce| {
            signed_login(self, nonce, subject)
        })
        .await
        .unwrap();
        (console, cookie_headers(&cookie))
    }
}

pub(super) fn cookie_headers(cookie: &axum::http::HeaderValue) -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    let pair = cookie.to_str().unwrap().split(';').next().unwrap();
    headers.insert(header::COOKIE, pair.parse().unwrap());
    headers
}

pub(super) async fn exchange(
    console: &ConsoleIdentity,
    issuer: &Issuer,
    prompt: Option<&str>,
    scope: &str,
    issue: impl FnOnce(&str) -> (String, Value, u64),
) -> Result<axum::http::HeaderValue, OidcError> {
    let (login, url) = console.begin(&axum::http::HeaderMap::new()).unwrap();
    let headers = cookie_headers(&login);
    assert!(console.remaining(&headers).is_none());
    assert_eq!(url.path(), "/oidc/authorize");
    let params: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
    assert_eq!(params.len(), 8 + usize::from(prompt.is_some()));
    assert_eq!(params.get("prompt").map(|v| v.as_ref()), prompt);
    assert!(!params.contains_key("max_age"));
    assert_eq!(params["response_type"], "code");
    assert_eq!(params["client_id"], CLIENT);
    assert_eq!(params["scope"], scope);
    assert_eq!(params["code_challenge_method"], "S256");
    let (token, jwks, _) = issue(&params["nonce"]);
    let code = KeyPair::new_user().public_key();
    let (result, body) = issuer
        .answer_login(console.finish(&headers, &code, &params["state"]), &token, jwks)
        .await;
    let form: std::collections::BTreeMap<_, _> = url::form_urlencoded::parse(&body).collect();
    assert_eq!(form.len(), 5);
    assert_eq!(form["client_id"], CLIENT);
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["redirect_uri"], params["redirect_uri"]);
    assert!(form["code"] == code.as_str());
    assert!(URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(form["code_verifier"].as_bytes())) == params["code_challenge"]);
    assert!(console.authenticate(&headers).is_none());
    assert!(console.finish(&headers, &code, &params["state"]).await.is_err());
    result
}

pub(super) fn signing_keys(issuer: &Issuer) -> Value {
    let key = &issuer.signing_key;
    json!({"keys": [{
        "kid": issuer.key_id, "kty": "RSA", "alg": "RS256", "use": "sig",
        "n": URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
        "e": URL_SAFE_NO_PAD.encode(key.e().to_bytes_be())
    }]})
}

pub(super) fn sign(issuer: &Issuer, body: &Value) -> String {
    let encoding = EncodingKey::from_rsa_der(issuer.signing_key.to_pkcs1_der().unwrap().as_bytes());
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(issuer.key_id.into());
    encode(&header, body, &encoding).unwrap()
}

pub(super) fn signed_login(issuer: &Issuer, nonce: &str, subject: &str) -> (String, Value, u64) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let mut body = claims(&issuer.issuer, now);
    body["sub"] = json!(subject);
    body["nonce"] = json!(nonce);
    (sign(issuer, &body), signing_keys(issuer), now)
}
