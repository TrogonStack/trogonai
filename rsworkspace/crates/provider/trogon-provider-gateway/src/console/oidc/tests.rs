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

use super::*;

const CONSOLE: &str = "https://console.example";
const CLIENT: &str = "console";
const PROVIDER: &str = "login.example";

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

#[test]
fn signed_claims_must_bind_the_login_to_the_expected_client_and_time_window() {
    let issuer = "https://login.example";
    let now = 1_000;
    let issued_at = UNIX_EPOCH + Duration::from_secs(now);
    let admits = |value: Value| {
        serde_json::from_value::<LoginClaims>(value)
            .is_ok_and(|claims| claims.deadline(issuer, CLIENT, "browser-nonce", issued_at).is_ok())
    };
    let valid = claims(issuer, now);
    assert!(admits(valid.clone()));
    let mut multi = valid.clone();
    multi["aud"] = json!([CLIENT, "other"]);
    assert!(!admits(multi.clone()));
    multi["azp"] = json!(CLIENT);
    assert!(admits(multi.clone()));
    multi["azp"] = json!("other");
    assert!(!admits(multi));
    for (field, value) in [
        ("iss", json!("https://different.example")),
        ("nonce", json!("another-login")),
        ("aud", json!("other")),
        ("aud", json!([])),
        ("azp", json!("other")),
        ("azp", Value::Null),
        ("iat", json!(now + 1)),
        ("iat", json!(now - 301)),
        ("iat", json!(1.5)),
        ("exp", json!(now)),
        ("exp", json!(u64::MAX)),
    ] {
        let mut invalid = valid.clone();
        invalid[field] = value;
        assert!(!admits(invalid), "{field}");
    }
    for field in ["iss", "aud", "sub", "nonce", "exp", "iat"] {
        let mut invalid = valid.clone();
        invalid.as_object_mut().unwrap().remove(field);
        assert!(!admits(invalid), "{field}");
    }
}

#[test]
fn oidc_urls_reject_credentials_queries_fragments_and_ambiguous_authorities() {
    for url in [
        "http://login.example",
        "https://person@localhost",
        "https://@login.example",
        "https:///login.example",
        "https://login.example/authorize?client_id=other",
        "https://login.example/#fragment",
        "https://login.example/with space",
        "https://login.example\\path",
    ] {
        assert!(https_url(url).is_none());
    }
}

#[test]
fn console_oidc_configuration_projects_to_the_shared_dashboard_contract() {
    let authentication = Oidc::authentication_contract("https://login.example", CLIENT, CONSOLE).unwrap();
    let json = serde_json::to_value(authentication).unwrap();
    assert_eq!(json["kind"], "DashboardAuthentication");
    assert_eq!(json["spec"]["publicOrigin"], CONSOLE);
    assert_eq!(json["spec"]["session"]["kind"], "gateway");
    assert_eq!(json["spec"]["methods"][0]["kind"], "oidc");
    assert!(json["spec"]["methods"][0]["spec"].get("clientSecretRef").is_none());
    assert_eq!(json["spec"]["methods"][0]["spec"]["scopes"], json!(["openid"]));
}

struct Issuer {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    client: Client,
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
        let client = transport()
            .resolve(PROVIDER, addr)
            .add_root_certificate(reqwest::Certificate::from_der(certified.cert.der()).unwrap())
            .build()
            .unwrap();
        Self {
            listener,
            acceptor: TlsAcceptor::from(Arc::new(tls)),
            client,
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

    async fn discover(&self, doc: Value, tenant: &TenantAccount) -> Result<Oidc, OidcError> {
        let (result, _) = tokio::join!(
            Oidc::discover_with(self.client.clone(), &self.issuer, CLIENT, CONSOLE, tenant),
            self.respond("GET /oidc/.well-known/openid-configuration", "200 OK", doc),
        );
        result
    }
}

#[tokio::test]
async fn invalid_local_settings_are_rejected_before_discovery() {
    trogon_std::tls::install_default_crypto_provider();
    let account = tenant();
    for (issuer, client, origin) in [
        ("http://login.example", CLIENT, CONSOLE),
        ("https://login.example", "", CONSOLE),
        ("https://login.example", CLIENT, "http://console.example"),
        ("https://login.example", CLIENT, "https://console.example/other"),
    ] {
        assert!(matches!(
            Oidc::discover(issuer, client, origin, &account).await,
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
        Oidc::discover_with(service.client.clone(), &service.issuer, CLIENT, CONSOLE, &tenant),
        service.respond(
            "GET /oidc/.well-known/openid-configuration",
            "302 Found\r\nLocation: /other",
            service.metadata()
        ),
    );
    assert!(matches!(result, Err(OidcError::Request)));
}

#[tokio::test]
async fn public_client_exchanges_the_code_for_a_verified_tenant_scoped_person_and_deadline() {
    let service = Issuer::new().await;
    let tenant = tenant();
    let oidc = service.discover(service.metadata(), &tenant).await.unwrap();
    let url = oidc.authorize_url("browser-state", "browser-nonce", "pkce-challenge");
    assert_eq!(url.path(), "/oidc/authorize");
    let params: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
    assert_eq!(params.len(), 9);
    assert_eq!(params["prompt"], "select_account");
    assert_eq!(params["response_type"], "code");
    assert_eq!(params["client_id"], CLIENT);
    assert_eq!(params["scope"], "openid");
    assert_eq!(params["state"], "browser-state");
    assert_eq!(params["nonce"], "browser-nonce");
    assert_eq!(params["redirect_uri"], "https://console.example/auth/callback");
    assert_eq!(params["code_challenge"], "pkce-challenge");
    assert_eq!(params["code_challenge_method"], "S256");

    let (token, jwks, now) = signed_login(&service, "browser-nonce", "person.example");
    let verifier = URL_SAFE_NO_PAD.encode(KeyPair::new_user().public_key());
    let code = KeyPair::new_user().public_key();
    let exercise = |nonce: &'static str, jwt: String| {
        let response = json!({"id_token":jwt});
        let keys = jwks.clone();
        let server = &service;
        let provider = &oidc;
        let code = &code;
        let verifier = &verifier;
        async move {
            let (result, body) = tokio::join!(provider.exchange(code, verifier, nonce), async {
                let request = server.respond("POST /oidc/token", "200 OK", response).await;
                server.respond("GET /oidc/jwks", "200 OK", keys).await;
                request
            });
            let form: std::collections::BTreeMap<_, _> = url::form_urlencoded::parse(&body).collect();
            assert_eq!(form.len(), 5);
            assert_eq!(form["client_id"], CLIENT);
            assert_eq!(form["grant_type"], "authorization_code");
            assert_eq!(form["redirect_uri"], "https://console.example/auth/callback");
            assert!(form["code"] == code.as_str());
            assert!(form["code_verifier"] == verifier.as_str());
            result
        }
    };
    let (person, expires) = exercise("browser-nonce", token.clone()).await.unwrap();
    assert_eq!(person.kind(), PrincipalKind::Person);
    assert_eq!(person.id().as_str().len(), 32);
    assert!(format!("_INBOX.{tenant}.{person}").len() <= 128);
    assert_eq!(expires, UNIX_EPOCH + Duration::from_secs(now + 600));
    assert!(matches!(
        exercise("another-login", token.clone()).await,
        Err(OidcError::Rejected)
    ));
    let mut tampered = token;
    tampered.push('x');
    assert!(matches!(
        exercise("browser-nonce", tampered).await,
        Err(OidcError::Rejected)
    ));
}

fn signing_keys(issuer: &Issuer) -> Value {
    let key = &issuer.signing_key;
    json!({"keys": [{
        "kid": "test", "kty": "RSA", "alg": "RS256", "use": "sig",
        "n": URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
        "e": URL_SAFE_NO_PAD.encode(key.e().to_bytes_be())
    }]})
}

fn sign(issuer: &Issuer, body: &Value) -> String {
    let encoding = EncodingKey::from_rsa_der(issuer.signing_key.to_pkcs1_der().unwrap().as_bytes());
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test".into());
    encode(&header, body, &encoding).unwrap()
}

fn signed_login(issuer: &Issuer, nonce: &str, subject: &str) -> (String, Value, u64) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let mut body = claims(&issuer.issuer, now);
    body["sub"] = json!(subject);
    body["nonce"] = json!(nonce);
    (sign(issuer, &body), signing_keys(issuer), now)
}

mod browser_tests;
