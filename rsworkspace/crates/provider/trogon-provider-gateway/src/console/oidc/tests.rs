use std::net::Ipv4Addr;
use std::sync::{Arc, LazyLock};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use nkeys::KeyPair;
use rand_core::OsRng;
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};

use a2a_auth_callout::credentials::oidc::OidcIssuerUrl;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{StatusCode, header};
use sha2::Digest as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_provider_gateway::console_identity::{ConsoleIdentity, OidcError};
use trogon_secrets_client::TenantAccount;
use url::Url;

const CONSOLE: &str = "https://console.example";
const CLIENT: &str = "console";
const PROVIDER: &str = "127.0.0.1";

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn claims(issuer: &str, now: u64) -> Value {
    json!({
        "iss": issuer,
        "aud": CLIENT,
        "sub": "person.example",
        "nonce": "browser-nonce",
        "iat": now,
        "exp": now + 600
    })
}

struct Issuer {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    ca: String,
    issuer: String,
    signing_key: LazyLock<RsaPrivateKey>,
}

impl Issuer {
    async fn new() -> Self {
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
            signing_key: LazyLock::new(|| RsaPrivateKey::new(&mut OsRng, 2048).unwrap()),
        }
    }

    fn metadata(&self) -> Value {
        json!({
            "issuer": self.issuer,
            "authorization_endpoint": format!("{}/authorize", self.issuer),
            "token_endpoint": format!("{}/token", self.issuer),
            "jwks_uri": format!("{}/jwks", self.issuer),
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
        })
    }

    async fn respond(&self, target: &str, status: &str, payload: Value) -> Vec<u8> {
        let (stream, _) = tokio::time::timeout(Duration::from_secs(10), self.listener.accept())
            .await
            .expect("issuer request deadline")
            .unwrap();
        let mut socket = BufReader::new(self.acceptor.accept(stream).await.unwrap());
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

    async fn discover(&self, doc: Value, tenant: &TenantAccount) -> Result<ConsoleIdentity, OidcError> {
        let (result, _) = tokio::join!(
            ConsoleIdentity::discover_for_tenant(&self.issuer, CLIENT, CONSOLE, tenant, Some(self.ca.as_bytes())),
            self.respond("GET /oidc/.well-known/openid-configuration", "200 OK", doc),
        );
        result
    }
}

#[tokio::test]
async fn invalid_local_settings_are_rejected_before_discovery() {
    trogon_std::tls::install_default_crypto_provider();
    let account = tenant();
    assert!(matches!(
        ConsoleIdentity::discover(
            "https://login.example",
            CLIENT,
            CONSOLE,
            &account,
            "owner",
            Some(b"invalid")
        )
        .await,
        Err(OidcError::Configuration)
    ));
    for owner in ["", " ", " foo", "abc\n"] {
        assert!(matches!(
            ConsoleIdentity::discover("https://login.example", CLIENT, CONSOLE, &account, owner, None).await,
            Err(OidcError::Configuration)
        ));
    }
    for (issuer, client, origin) in [
        ("http://login.example", CLIENT, CONSOLE),
        ("https://login.example", "", CONSOLE),
        ("https://login.example", CLIENT, "http://console.example"),
        ("https://login.example", CLIENT, "https://console.example/other"),
    ] {
        assert!(matches!(
            ConsoleIdentity::discover_for_tenant(issuer, client, origin, &account, None).await,
            Err(OidcError::Configuration)
        ));
    }
}

#[tokio::test]
async fn discovery_pins_the_issuer_and_rejects_cross_origin_endpoints_or_plain_pkce() {
    let service = Issuer::new().await;
    let tenant = tenant();
    for field in ["issuer", "authorization_endpoint", "token_endpoint", "jwks_uri"] {
        let mut doc = service.metadata();
        doc[field] = json!("https://other.example/oidc");
        assert!(matches!(
            service.discover(doc, &tenant).await,
            Err(OidcError::Discovery)
        ));
    }
    let mut doc = service.metadata();
    doc["code_challenge_methods_supported"] = json!(["plain"]);
    assert!(matches!(
        service.discover(doc, &tenant).await,
        Err(OidcError::Discovery)
    ));
    let (result, _) = tokio::join!(
        ConsoleIdentity::discover_for_tenant(&service.issuer, CLIENT, CONSOLE, &tenant, Some(service.ca.as_bytes())),
        service.respond(
            "GET /oidc/.well-known/openid-configuration",
            "302 Found\r\nLocation: /other",
            service.metadata()
        ),
    );
    assert!(matches!(result, Err(OidcError::Request)));
}

fn cookie_headers(cookie: &axum::http::HeaderValue) -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    let pair = cookie.to_str().unwrap().split(';').next().unwrap();
    headers.insert(header::COOKIE, pair.parse().unwrap());
    headers
}

enum Proof {
    Signed,
    WrongNonce,
    Tampered,
}

async fn complete(
    issuer: &Issuer,
    console: &ConsoleIdentity,
    subject: &str,
    proof: Proof,
    prompt: Option<&str>,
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
    assert_eq!(params["scope"], "openid");
    assert_eq!(params["code_challenge_method"], "S256");
    let nonce = if matches!(proof, Proof::WrongNonce) {
        "another-login"
    } else {
        &params["nonce"]
    };
    let (mut token, jwks, _) = signed_login(issuer, nonce, subject);
    if matches!(proof, Proof::Tampered) {
        token.push('x');
    }
    let code = KeyPair::new_user().public_key();
    let (result, body) = tokio::join!(console.finish(&headers, &code, &params["state"]), async {
        let body = issuer
            .respond("POST /oidc/token", "200 OK", json!({"id_token":token}))
            .await;
        issuer.respond("GET /oidc/jwks", "200 OK", jwks).await;
        body
    });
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

#[tokio::test]
async fn public_client_exchanges_the_code_for_a_verified_tenant_scoped_person_and_deadline() {
    let service = Issuer::new().await;
    let tenant = tenant();
    let console = service.discover(service.metadata(), &tenant).await.unwrap();
    let (_, url) = console.begin(&axum::http::HeaderMap::new()).unwrap();
    let params: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
    assert_eq!(params["redirect_uri"], "https://console.example/auth/callback");
    let active = complete(
        &service,
        &console,
        "person.example",
        Proof::Signed,
        Some("select_account"),
    )
    .await
    .unwrap();
    let headers = cookie_headers(&active);
    let person = console.authenticate(&headers).unwrap();
    assert_eq!(person.kind(), PrincipalKind::Person);
    assert_eq!(person.id().as_str().len(), 32);
    assert!(format!("_INBOX.{tenant}.{person}").len() <= 128);
    let ttl = console.remaining(&headers).unwrap();
    assert!(ttl > Duration::from_secs(570) && ttl <= Duration::from_secs(600));
    for proof in [Proof::WrongNonce, Proof::Tampered] {
        assert!(matches!(
            complete(&service, &console, "person.example", proof, Some("select_account")).await,
            Err(OidcError::Rejected)
        ));
    }
}

#[tokio::test]
async fn local_sign_in_allows_issuer_sso_and_requires_the_configured_subject() {
    let service = Issuer::new().await;
    let tenant = tenant();
    let (result, _) = tokio::join!(
        ConsoleIdentity::discover(
            &service.issuer,
            CLIENT,
            CONSOLE,
            &tenant,
            "owner.example",
            Some(service.ca.as_bytes())
        ),
        service.respond(
            "GET /oidc/.well-known/openid-configuration",
            "200 OK",
            service.metadata()
        )
    );
    let console = result.unwrap();
    for (subject, proof) in [("other.example", Proof::Signed), ("owner.example", Proof::WrongNonce)] {
        assert!(matches!(
            complete(&service, &console, subject, proof, None).await,
            Err(OidcError::Rejected)
        ));
    }
    let active = complete(&service, &console, "owner.example", Proof::Signed, None)
        .await
        .unwrap();
    let headers = cookie_headers(&active);
    let expected = a2a_auth_callout::TenantMembership::for_oidc_subject(
        a2a_auth_callout::TenantAccount::parse(tenant.as_str()).unwrap(),
        &OidcIssuerUrl::parse(&service.issuer).unwrap(),
        &a2a_auth_callout::jwt::ExternalSubject::new("owner.example").unwrap(),
    )
    .unwrap();
    assert_eq!(console.authenticate(&headers).as_ref(), Some(expected.principal()));
    assert!(console.binding(&headers).is_some());
    assert!(console.remaining(&headers).is_some());
    let _ = console.logout(&headers);
    assert!(console.authenticate(&headers).is_none());
    assert!(console.binding(&headers).is_none());
    assert!(console.remaining(&headers).is_none());
}

fn signed_login(issuer: &Issuer, nonce: &str, subject: &str) -> (String, Value, u64) {
    let key = &issuer.signing_key;
    let encoding = EncodingKey::from_rsa_der(key.to_pkcs1_der().unwrap().as_bytes());
    let jwks = json!({"keys": [{
        "kid": "test", "kty": "RSA", "alg": "RS256", "use": "sig",
        "n": URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
        "e": URL_SAFE_NO_PAD.encode(key.e().to_bytes_be())
    }]});
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test".into());
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let mut body = claims(&issuer.issuer, now);
    body["sub"] = json!(subject);
    body["nonce"] = json!(nonce);
    let token = encode(&header, &body, &encoding).unwrap();
    (token, jwks, now)
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep browser integration tests grouped under the OIDC test directory"
    )
)]
#[path = "tests/browser_tests.rs"]
mod browser_tests;
