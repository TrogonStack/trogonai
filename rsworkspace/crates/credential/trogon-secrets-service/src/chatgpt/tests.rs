use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex};

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode, header},
    routing::{get, post},
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, rand_core::OsRng, traits::PublicKeyParts};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::net::TcpListener;

use super::*;

const REDIRECT: &str = "http://127.0.0.1:56789/auth/callback";
pub(super) const CLIENT: &str = "issued-application";
static KEY: LazyLock<RsaPrivateKey> = LazyLock::new(|| RsaPrivateKey::new(&mut OsRng, 2048).unwrap());

fn start(client: &ChatGpt, existing: Option<Registration>) -> Authorization {
    let host = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, b"test.example");
    client
        .authorize(&host.urn().to_string(), "Local Console", REDIRECT, existing)
        .unwrap()
}

pub(super) fn signed(claims: &Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test".into());
    let encoding = EncodingKey::from_rsa_der(KEY.to_pkcs1_der().unwrap().as_bytes());
    encode(&header, claims, &encoding).unwrap()
}

fn claims(attempt: &Authorization) -> Value {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    json!({
        "iss": attempt.client.issuer, "aud": CLIENT, "nonce": attempt.nonce, "sub": "account",
        "iat":now, "exp": now+600,
    })
}

pub(super) struct Issuer {
    pub(super) client: ChatGpt,
    reply: Arc<Mutex<(StatusCode, HeaderMap, String)>>,
    requests: Arc<Mutex<Vec<BTreeMap<String, String>>>>,
    serving: tokio::task::JoinHandle<()>,
}

impl Drop for Issuer {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

impl Issuer {
    pub(super) async fn new() -> Self {
        trogon_std::tls::install_default_crypto_provider();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = ChatGpt::loopback(listener.local_addr().unwrap().port()).unwrap();
        let reply = Arc::new(Mutex::new((StatusCode::OK, HeaderMap::new(), String::new())));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let response = reply.clone();
        let app = Router::new()
            .route(
                "/api/accounts/oauth/token",
                post(move |body: String| async move {
                    let form = form_urlencoded::parse(body.as_bytes()).into_owned().collect();
                    recorded.lock().unwrap().push(form);
                    response.lock().unwrap().clone()
                }),
            )
            .route(
                "/.well-known/jwks.json",
                get(|| async {
                    Json(json!({"keys":[{
                        "kid":"test","kty":"RSA","alg":"RS256","use":"sig",
                        "n": URL_SAFE_NO_PAD.encode(KEY.n().to_bytes_be()),
                        "e": URL_SAFE_NO_PAD.encode(KEY.e().to_bytes_be()),
                    }]}))
                }),
            );
        let serving = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            client,
            reply,
            requests,
            serving,
        }
    }

    pub(super) fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub(super) fn respond(&self, body: Value) {
        self.reply_with(StatusCode::OK, "application/json", &body.to_string());
    }

    fn reply_with(&self, status: StatusCode, mime: &'static str, body: &str) {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, mime.parse().unwrap());
        *self.reply.lock().unwrap() = (status, headers, body.to_owned());
    }

    fn initial(&self, attempt: &Authorization) -> Value {
        json!({
            "token_type":"Bearer", "access_token":random().unwrap(), "refresh_token":random().unwrap(),
            "id_token":signed(&claims(attempt)), "scope":SCOPE, "expires_in":300, "resource": RESOURCE,
        })
    }
}

fn callback(attempt: &Authorization) -> String {
    format!(
        "{REDIRECT}?state={}&iss={}&code={}&client_id={CLIENT}",
        attempt.state(),
        attempt.client.issuer,
        random().unwrap()
    )
}

#[test]
fn pins_openai_endpoints_and_checks_the_browser_return_before_exchange() {
    trogon_std::tls::install_default_crypto_provider();
    let client = ChatGpt::production().unwrap();
    let auth = start(&client, None);
    assert!(
        auth.location()
            .starts_with("https://auth.openai.com/api/accounts/authorize?")
    );
    assert_eq!(
        client.token_endpoint(),
        "https://auth.openai.com/api/accounts/oauth/token"
    );
    let valid = callback(&auth);
    assert!(auth.validate_callback(&valid).is_ok());
    for wrong in [
        valid.replace("127.0.0.1", "localhost"),
        valid.replace("56789", "56788"),
        valid.replace(auth.state(), "unbound"),
        valid.replace(ISSUER, "https://other.example"),
        valid.replace(CLIENT, DYNAMIC),
        valid.replace(CLIENT, "invalid+client"),
        valid.replace(&format!("&client_id={CLIENT}"), ""),
        format!("{valid}&state=anything"),
        format!("{valid}&iss=other"),
        format!("{valid}&code=other"),
        format!("{valid}&client_id={CLIENT}"),
        format!("{valid}&error=access_denied"),
        format!("{valid}&error_code=3p_login_workspace_scope_denied"),
        format!("{valid}&error_description=unexpected"),
        format!("{REDIRECT}?state={}&error=access_denied&error=refused", auth.state()),
        format!("{REDIRECT}?state={}&error=", auth.state()),
        format!(
            "{REDIRECT}?state={}&error=access_denied&iss=https://other.example",
            auth.state()
        ),
        format!("{valid}#fragment"),
    ] {
        assert_eq!(auth.validate_callback(&wrong), Err(Error::Callback));
    }
    let denied = format!("{REDIRECT}?state={}&error=access_denied", auth.state());
    assert_eq!(auth.validate_callback(&denied), Err(Error::Denied));
    assert!(ChatGpt::loopback(0).is_err());
    let host = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, b"test.example")
        .urn()
        .to_string();
    for redirect in [
        "https://other.example/auth/callback",
        "http://127.0.0.1:1234/auth/callback?bad",
        "http://127.0.0.1:1234/other",
    ] {
        assert!(client.authorize(&host, "Local", redirect, None).is_err());
    }
}

#[tokio::test]
async fn enrolls_with_pkce_then_reuses_registration_and_rotates_refresh() {
    let issuer = Issuer::new().await;
    let auth = start(&issuer.client, None);
    let query: BTreeMap<_, _> = auth.location.query_pairs().into_owned().collect();
    assert_eq!(query["client_id"], DYNAMIC);
    assert_eq!(query["agent_name_hint"], "Local Console");
    assert_eq!(query["scope"], SCOPE);
    assert_eq!(query["resource"], RESOURCE);
    assert_eq!(query["code_challenge_method"], "S256");
    assert!(!query.contains_key("code_verifier"));
    let redirect = callback(&auth);
    issuer.respond(issuer.initial(&auth));
    let grant = auth.exchange(&redirect).await.unwrap();
    let subject = serde_json::to_vec(&[issuer.client.issuer.as_str(), CLIENT, "account"]).unwrap();
    assert!(grant.registration.subject_hash == URL_SAFE_NO_PAD.encode(Sha256::digest(subject)));
    {
        let calls = issuer.requests.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let form = &calls[0];
        assert!(form["client_id"] == CLIENT && form["resource"] == RESOURCE && form["redirect_uri"] == REDIRECT);
        assert!(URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())) == query["code_challenge"]);
    }
    let persisted = serde_json::to_vec(&grant.registration).unwrap();
    let restored = start(&issuer.client, Some(serde_json::from_slice(&persisted).unwrap()));
    assert!(!restored.location().contains("agent_name_hint"));
    assert!(
        restored
            .location
            .query_pairs()
            .any(|(key, value)| key == "client_id" && value == CLIENT)
    );
    assert!(restored.state() != query["state"] && restored.nonce != query["nonce"]);
    let valid = callback(&restored);
    assert!(restored.validate_callback(&valid.replace(CLIENT, "another")).is_err());
    issuer.respond(issuer.initial(&restored));
    let returned = restored
        .exchange(&valid.replace(&format!("&client_id={CLIENT}"), ""))
        .await
        .unwrap();
    assert!(returned.registration == grant.registration);
    let rotated = random().unwrap();
    issuer.respond(
        json!({"token_type":"bearer","access_token":random().unwrap(),"expires_in":120,"refresh_token":rotated}),
    );
    let renewed = issuer
        .client
        .refresh(&grant.registration, grant.refresh.clone())
        .await
        .unwrap();
    assert!(renewed.refresh.as_str() == rotated && renewed.registration == grant.registration);
    assert!(renewed.scopes.iter().any(|s| s == "chatgpt.tokens.use.direct"));
    issuer.respond(json!({"token_type":"Bearer","access_token":random().unwrap(),"expires_in":120}));
    let current = issuer
        .client
        .refresh(&grant.registration, renewed.refresh)
        .await
        .unwrap();
    assert!(current.refresh.as_str() == rotated);
    let calls = issuer.requests.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert!(calls[2]["refresh_token"] == grant.refresh.as_str() && calls[3]["refresh_token"] == rotated);
    assert!(calls[3]["resource"] == RESOURCE && calls[3]["client_id"] == CLIENT);
}

#[tokio::test]
async fn rejects_invalid_identities_and_cross_account_reconnection() {
    let issuer = Issuer::new().await;
    let auth = start(&issuer.client, None);
    let now = OffsetDateTime::now_utc().unix_timestamp();
    for (key, value) in [
        ("nonce", json!("other")),
        ("iss", json!("https://other.example")),
        ("sub", json!("")),
        ("aud", json!("another-client")),
        ("aud", json!([CLIENT, "another"])),
        ("azp", json!("another")),
        ("azp", Value::Null),
        ("exp", json!(now - 60)),
        ("iat", json!(now + 600)),
        ("at_hash", json!("invalid")),
    ] {
        let mut invalid = claims(&auth);
        invalid[key] = value;
        let token = signed(&invalid);
        let result = issuer
            .client
            .verify_identity(&token, CLIENT, Some(&auth.nonce), "")
            .await;
        assert!(matches!(result, Err(Error::Identity)));
    }
    let mut invalid = signed(&claims(&auth));
    invalid.push('x');
    assert!(
        issuer
            .client
            .verify_identity(&invalid, CLIENT, Some(&auth.nonce), "")
            .await
            .is_err()
    );
    let registration = Registration {
        client_id: CLIENT.into(),
        subject_hash: random().unwrap(),
    };
    let next = start(&issuer.client, Some(registration.clone()));
    let redirect = callback(&next);
    issuer.respond(issuer.initial(&next));
    assert!(matches!(next.exchange(&redirect).await, Err(Error::AccountMismatch)));
    let refresh = SecretString::new(random().unwrap()).unwrap();
    assert!(matches!(
        issuer.client.refresh(&registration, refresh).await,
        Err(Error::AccountMismatch)
    ));
}

#[tokio::test]
async fn rejects_scope_downgrades_and_wrong_resource_without_retry() {
    let issuer = Issuer::new().await;
    let registration = Registration {
        client_id: CLIENT.into(),
        subject_hash: random().unwrap(),
    };
    for (key, value) in [
        ("scope", json!("resource.invoke")),
        ("scope", json!("chatgpt.tokens.use.direct")),
        ("resource", json!("https://other.example")),
        ("client_id", json!("other")),
        ("expires_in", json!(0)),
    ] {
        let auth = start(&issuer.client, None);
        let mut reply = issuer.initial(&auth);
        reply[key] = value;
        issuer.respond(reply);
        let redirect = callback(&auth);
        assert!(auth.exchange(&redirect).await.is_err());
        let refresh = SecretString::new(random().unwrap()).unwrap();
        assert!(issuer.client.refresh(&registration, refresh).await.is_err());
    }
    assert_eq!(issuer.requests.lock().unwrap().len(), 10);
}

#[tokio::test]
async fn explicit_nulls_cannot_bypass_checks_on_a_rotated_token() {
    let issuer = Issuer::new().await;
    let auth = start(&issuer.client, None);
    let callback = callback(&auth);
    issuer.respond(issuer.initial(&auth));
    let initial = auth.exchange(&callback).await.unwrap();
    for name in ["scope", "resource", "client_id", "id_token", "refresh_token"] {
        let mut reply = json!({"token_type":"Bearer","access_token":random().unwrap(),"expires_in":120});
        reply[name] = Value::Null;
        issuer.respond(reply);
        let result = issuer
            .client
            .refresh(&initial.registration, SecretString::new(random().unwrap()).unwrap())
            .await;
        assert!(matches!(result, Err(Error::Exchange)));
    }
}

#[tokio::test]
async fn earliest_refresh_at_follows_each_exchange_and_rounds_up_fractional_seconds() {
    let issuer = Issuer::new().await;
    let auth = start(&issuer.client, None);
    let mut body = issuer.initial(&auth);
    body["earliest_refresh_at"] = json!("2026-11-07T13:07:09.123Z");
    issuer.respond(body);
    let redirect = callback(&auth);
    let mut grant = auth.exchange(&redirect).await.unwrap();
    assert_eq!(grant.earliest_refresh_at, Some(1_794_056_830));
    for (window, expected) in [
        (Some(json!(1_794_057_500)), Some(1_794_057_500)),
        (Some(Value::Null), None),
        (None, None),
    ] {
        let mut body = json!({"token_type":"Bearer", "access_token":random().unwrap(), "expires_in":120});
        if let Some(window) = window {
            body["earliest_refresh_at"] = window;
        }
        issuer.respond(body);
        grant = issuer.client.refresh(&grant.registration, grant.refresh).await.unwrap();
        assert_eq!(grant.earliest_refresh_at, expected);
    }
}

#[tokio::test]
async fn rejects_malformed_earliest_refresh_at() {
    let issuer = Issuer::new().await;
    for invalid in [json!("yesterday"), json!(-1), json!(false), json!({}), json!(i64::MAX)] {
        let auth = start(&issuer.client, None);
        let mut body = issuer.initial(&auth);
        body["earliest_refresh_at"] = invalid;
        issuer.respond(body);
        let redirect = callback(&auth);
        assert!(matches!(auth.exchange(&redirect).await, Err(Error::Exchange)));
    }
}

#[tokio::test]
async fn only_explicit_invalid_grant_on_refresh_requires_reconnect() {
    let issuer = Issuer::new().await;
    let registration = Registration {
        client_id: CLIENT.into(),
        subject_hash: random().unwrap(),
    };
    let failure = r#"{"error":"invalid_grant","error_description":"private provider detail"}"#;
    let json = "application/json";
    let unknown = "exchange_failed";
    let cases = [
        (400, "application/json; charset=utf-8", failure, "invalid_grant"),
        (401, json, failure, "invalid_grant"),
        (401, json, r#"{"error":"unauthorized"}"#, unknown),
        (401, json, r#"{"error":"invalid_client"}"#, unknown),
        (400, json, r#"{"error":"invalid_grant","error":"other"}"#, unknown),
        (
            400,
            json,
            r#"{"error":"invalid_grant","access_token":"unexpected"}"#,
            unknown,
        ),
        (
            400,
            json,
            r#"{"error":"invalid_grant","refresh_token":"unexpected"}"#,
            unknown,
        ),
        (400, json, r#"{"error":"invalid_grant","id_token":null}"#, unknown),
        (400, json, r#"{"error_description":"invalid_grant"}"#, unknown),
        (400, json, r#"{"error":"invalid_grant""#, unknown),
        (401, "text/html", failure, unknown),
        (200, json, failure, unknown),
        (302, json, failure, unknown),
        (503, json, failure, unknown),
        (429, json, failure, "rate_limited"),
    ];
    for (status, mime, body, expected) in cases {
        issuer.reply_with(StatusCode::from_u16(status).unwrap(), mime, body);
        let refresh = SecretString::new(random().unwrap()).unwrap();
        let error = issuer.client.refresh(&registration, refresh).await.err().unwrap();
        assert_eq!(error.outcome(), expected, "status {status}");
        assert!(!format!("{error:?}").contains("private provider detail"));
    }
    issuer.reply_with(StatusCode::BAD_REQUEST, "application/json", failure);
    let auth = start(&issuer.client, None);
    let redirect = callback(&auth);
    assert!(matches!(auth.exchange(&redirect).await, Err(Error::Exchange)));
    assert_eq!(issuer.request_count(), cases.len() + 1);
}

#[tokio::test]
async fn refresh_throttling_limits_retry_after_without_replaying_or_disclosing_the_body() {
    let issuer = Issuer::new().await;
    let registration = Registration {
        client_id: CLIENT.into(),
        subject_hash: random().unwrap(),
    };
    let cases: &[(&[&str], Option<u64>)] = &[
        (&["17"], Some(17)),
        (&["99999999999999999999999999"], Some(8 * 3600)),
        (&["Fri, 31 Dec 9999 23:59:59 GMT"], Some(8 * 3600)),
        (&["17", "90"], None),
        (&["-1"], None),
        (&["invalid"], None),
        (&[], None),
    ];
    for &(headers, seconds) in cases {
        issuer.reply_with(StatusCode::TOO_MANY_REQUESTS, "text/plain", "private provider detail");
        for value in headers {
            issuer
                .reply
                .lock()
                .unwrap()
                .1
                .append(header::RETRY_AFTER, value.parse().unwrap());
        }
        let refresh = SecretString::new(random().unwrap()).unwrap();
        let error = issuer.client.refresh(&registration, refresh).await.err().unwrap();
        assert_eq!(
            error,
            Error::RateLimited {
                retry_after: seconds.map(Duration::from_secs)
            }
        );
    }
    assert_eq!(issuer.request_count(), cases.len());
}
