use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use a2a_auth_callout::{
    AudienceAccount,
    credentials::oidc::{BearerToken, JwksOidcVerifier, OidcIssuerUrl, OidcVerifier},
};
use axum::{
    Router,
    extract::State,
    routing::{get, post},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use board_runtime::{Store, test_support::Server};
use connectrpc::ErrorCode;
use futures_util::TryStreamExt;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, jwk::JwkSet};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, rand_core::OsRng, traits::PublicKeyParts};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trogon_dashboard_auth::{
    AUTHENTICATION_CONFIG_PATH, PublicDashboardAuthentication, WELL_KNOWN_AUTHENTICATION_PATH,
};
use trogon_std::env::InMemoryEnv;

use super::config::{
    BrowserAccess, ClientAuthentication, ClientId, ClientSecret, PublicUrl, SessionLifetime, SignInConfig,
    SignInConfigError, TokenEntry,
};
use super::constants::{
    BROWSER_TOKEN_ENTRY, CLIENT_ID, CLIENT_SECRET_FILE, LOCAL_DEVELOPMENT, PUBLIC_URL, REPLACED_KEY_PREFIX,
    SESSION_COOKIE, SESSION_LIFETIME_SECS, SESSIONS_BUCKET, TOKEN_AUTH_METHOD, TRANSACTION_COOKIE,
};
use super::cookies;
use super::provider::{ProviderError, ProviderMetadata, http_client};
use super::return_to::ReturnTo;
use super::routes::{BrowserRoutes, BrowserSignIn, SignInReadiness, SignInSetup};
use super::secrets::{BindingKey, BrowserBinding, CodeVerifier, Nonce, OAuthState, SessionId};
use super::startup::{Backoff, PreparedSignIn, SetupError, until_ready};
use super::store::{self, BrowserSessions, PendingSignIn, Replacement, Revocation, SessionIdentity, Transactions};
use crate::auth::{Authority, TenantAuthority};

const ISSUER: &str = "https://issuer.example.invalid";
const TENANT: &str = "board-test";
const CLIENT: &str = "board-web";
const SECRET: &str = "client secret: with reserved & characters";
const BEARER_AUDIENCE: &str = "board";

// ---------------------------------------------------------------- configuration

fn env(vars: &[(&str, &str)]) -> InMemoryEnv {
    let env = InMemoryEnv::new();
    for (key, value) in vars {
        env.set(*key, *value);
    }
    env
}

#[test]
fn sign_in_stays_off_when_nothing_is_configured() {
    assert_eq!(SignInConfig::from_env(&env(&[])), Ok(None));
}

#[test]
fn partial_sign_in_configuration_fails_and_names_what_is_missing() {
    let error = SignInConfig::from_env(&env(&[(PUBLIC_URL, "https://board.example.com")])).unwrap_err();
    let SignInConfigError::Partial(missing) = &error else {
        panic!("expected a partial configuration error, got {error:?}");
    };
    assert!(missing.contains(CLIENT_ID) && missing.contains(CLIENT_SECRET_FILE));
    assert!(!missing.contains(PUBLIC_URL));
    let error = SignInConfig::from_env(&env(&[(CLIENT_ID, CLIENT), (CLIENT_SECRET_FILE, "/run/secret")])).unwrap_err();
    assert!(matches!(error, SignInConfigError::Partial(missing) if missing.contains(PUBLIC_URL)));
}

#[test]
fn complete_configuration_parses_with_a_default_lifetime() {
    let vars = [
        (PUBLIC_URL, "https://board.example.com"),
        (CLIENT_ID, CLIENT),
        (CLIENT_SECRET_FILE, "/run/secret"),
    ];
    let config = SignInConfig::from_env(&env(&vars)).unwrap().unwrap();
    assert_eq!(config.public_url.origin(), "https://board.example.com");
    assert_eq!(
        config.public_url.redirect_uri().as_str(),
        "https://board.example.com/auth/callback"
    );
    assert_eq!(config.session_lifetime, SessionLifetime::default());
    let mut with_lifetime = vars.to_vec();
    with_lifetime.push((SESSION_LIFETIME_SECS, "3600"));
    let config = SignInConfig::from_env(&env(&with_lifetime)).unwrap().unwrap();
    assert_eq!(config.session_lifetime.as_duration(), Duration::from_secs(3600));
    for invalid in ["10", "99999999", "soon"] {
        let mut vars = vars.to_vec();
        vars.push((SESSION_LIFETIME_SECS, invalid));
        assert_eq!(
            SignInConfig::from_env(&env(&vars)),
            Err(SignInConfigError::SessionLifetime)
        );
    }
}

#[test]
fn complete_configuration_projects_to_the_shared_dashboard_authentication_contract() {
    let config = SignInConfig::from_env(&env(&[
        (PUBLIC_URL, "https://board.example.com"),
        (CLIENT_ID, CLIENT),
        (CLIENT_SECRET_FILE, "/run/secrets/board-oidc"),
    ]))
    .unwrap()
    .unwrap();
    let authentication = config.dashboard_authentication(ISSUER).unwrap();
    let json = serde_json::to_value(authentication).unwrap();
    assert_eq!(json["kind"], "DashboardAuthentication");
    assert_eq!(json["spec"]["publicOrigin"], "https://board.example.com");
    assert_eq!(json["spec"]["methods"][0]["kind"], "oidc");
    assert_eq!(json["spec"]["methods"][0]["spec"]["clientId"], CLIENT);
    assert_eq!(json["spec"]["methods"][0]["spec"]["scopes"], json!(["openid"]));
}

const SIGN_IN_VARS: [(&str, &str); 3] = [
    (PUBLIC_URL, "https://board.example.com"),
    (CLIENT_ID, CLIENT),
    (CLIENT_SECRET_FILE, "/run/secret"),
];

#[test]
fn token_entry_is_off_unless_named_local_development() {
    assert_eq!(
        BrowserAccess::from_env(&env(&[])),
        Ok(BrowserAccess::WithoutSignIn(TokenEntry::Off))
    );
    assert_eq!(
        BrowserAccess::from_env(&env(&[(BROWSER_TOKEN_ENTRY, "")])),
        Ok(BrowserAccess::WithoutSignIn(TokenEntry::Off))
    );
    assert_eq!(
        BrowserAccess::from_env(&env(&[(BROWSER_TOKEN_ENTRY, LOCAL_DEVELOPMENT)])),
        Ok(BrowserAccess::WithoutSignIn(TokenEntry::LocalDevelopment))
    );
}

#[test]
fn any_other_token_entry_value_stops_startup() {
    for invalid in [
        "true",
        "1",
        "on",
        "Local-Development",
        " local-development",
        "local-development ",
    ] {
        assert_eq!(
            BrowserAccess::from_env(&env(&[(BROWSER_TOKEN_ENTRY, invalid)])),
            Err(SignInConfigError::TokenEntry),
            "{invalid:?}"
        );
        let mut vars = SIGN_IN_VARS.to_vec();
        vars.push((BROWSER_TOKEN_ENTRY, invalid));
        assert_eq!(
            BrowserAccess::from_env(&env(&vars)),
            Err(SignInConfigError::TokenEntry),
            "{invalid:?} with sign-in"
        );
    }
}

#[test]
fn sign_in_wins_over_token_entry() {
    let mut vars = SIGN_IN_VARS.to_vec();
    vars.push((BROWSER_TOKEN_ENTRY, LOCAL_DEVELOPMENT));
    let access = BrowserAccess::from_env(&env(&vars)).unwrap();
    assert!(matches!(access, BrowserAccess::SignIn(_)), "{access:?}");
}

#[test]
fn public_url_is_a_secure_bare_origin() {
    for valid in [
        "https://board.example.com",
        "https://board.example.com/",
        "http://127.0.0.1:8080",
        "http://localhost:3000",
    ] {
        assert!(PublicUrl::parse(valid).is_ok(), "{valid}");
    }
    for invalid in [
        "http://board.example.com",
        "https://board.example.com/board",
        "https://board.example.com/?x=1",
        "https://user:pass@board.example.com",
        "board.example.com",
    ] {
        assert_eq!(
            PublicUrl::parse(invalid),
            Err(SignInConfigError::PublicUrl),
            "{invalid}"
        );
    }
}

#[test]
fn the_redirect_uri_has_no_doubled_slash_for_a_trailing_slash_origin() {
    for origin in ["https://board.example.com", "https://board.example.com/"] {
        assert_eq!(
            PublicUrl::parse(origin).unwrap().redirect_uri().as_str(),
            "https://board.example.com/auth/callback"
        );
    }
}

#[test]
fn client_secret_never_prints_and_rejects_blank_files() {
    let secret = ClientSecret::parse("hunter2\n").unwrap();
    assert_eq!(secret.expose(), "hunter2");
    assert!(!format!("{secret:?}").contains("hunter2"));
    assert_eq!(ClientSecret::parse("\n").unwrap_err(), SignInConfigError::ClientSecret);
    assert!(ClientId::parse("has space").is_err());
}

#[test]
fn return_to_never_lands_on_a_sign_in_route_through_dot_segments() {
    for sneaky in [
        "/board/../auth/session",
        "/board/./../auth/logout",
        "/board/%2e%2e/auth/session",
        "/board/%2E%2E/auth/session",
        "/board/.%2e/auth/session",
        "/board/..%2fauth/session",
        "/board%2f..%2fauth%2fsession",
        "/%61uth/session",
        "/auth",
        "/auth?x=1",
        "/a/../auth/callback?code=x",
        "/board/%5c..",
        "/board/%ff",
    ] {
        assert_eq!(ReturnTo::parse(sneaky), None, "{sneaky:?}");
        assert_eq!(
            ReturnTo::parse_or_default(Some(sneaky)).as_str(),
            "/board",
            "{sneaky:?}"
        );
    }
    // Dot segments that stay inside Board, and a query that merely mentions /auth/, are fine.
    for fine in [
        "/board/../board/inspect?board=brd_1",
        "/board/./inspect?next=/auth/session",
        "/board/%2e/inspect",
        "/authors",
        "/board?return=%2e%2e%2fauth",
    ] {
        assert_eq!(
            ReturnTo::parse(fine).map(|r| r.as_str().to_owned()),
            Some(fine.to_owned()),
            "{fine:?}"
        );
    }
}

#[test]
fn return_to_only_accepts_same_origin_paths() {
    for valid in ["/board", "/board/inspect?board=brd_1", "/"] {
        assert_eq!(
            ReturnTo::parse(valid).map(|r| r.as_str().to_owned()),
            Some(valid.to_owned())
        );
    }
    for invalid in [
        "//evil.example",
        "/\\evil.example",
        "https://evil.example/",
        "board",
        "/a b",
        "/auth/logout",
        "/x\u{0007}",
        "",
    ] {
        assert_eq!(ReturnTo::parse(invalid), None, "{invalid:?}");
    }
    assert_eq!(ReturnTo::parse_or_default(Some("//evil.example")).as_str(), "/board");
    assert_eq!(ReturnTo::parse_or_default(None).as_str(), "/board");
}

// ---------------------------------------------------------------- secrets and cookies

#[test]
fn pkce_challenge_matches_the_rfc_7636_example() {
    let verifier = CodeVerifier::parse("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk").unwrap();
    assert_eq!(
        verifier.challenge().as_str(),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn opaque_values_are_256_random_bits_in_canonical_form() {
    let state = OAuthState::generate().unwrap();
    assert_eq!(state.expose().len(), 43);
    assert_ne!(state, OAuthState::generate().unwrap());
    assert!(OAuthState::parse(state.expose()).is_some());
    for invalid in ["", "short", &format!("{}=", state.expose()), &"A".repeat(44)] {
        assert!(OAuthState::parse(invalid).is_none(), "{invalid}");
    }
    let session = SessionId::generate().unwrap();
    assert!(!format!("{session:?}").contains(session.as_str()));
    assert_ne!(session.storage_key(), session.as_str());
}

#[test]
fn browser_binding_digest_is_keyed_and_verified() {
    let key = BindingKey::new(&ClientSecret::parse(SECRET).unwrap()).unwrap();
    let other = BindingKey::new(&ClientSecret::parse("another secret").unwrap()).unwrap();
    let binding = BrowserBinding::generate().unwrap();
    let digest = key.digest(&binding);
    assert!(key.verify(&binding, &digest));
    assert!(!key.verify(&BrowserBinding::generate().unwrap(), &digest));
    assert!(!other.verify(&binding, &digest));
    assert_ne!(digest, binding.expose().as_bytes());
}

#[test]
fn nonce_comparison_is_exact() {
    let nonce = Nonce::generate().unwrap();
    assert!(nonce.matches(nonce.expose()));
    assert!(!nonce.matches(&nonce.expose()[1..]));
    assert!(!nonce.matches(""));
}

#[test]
fn cookies_are_host_only_secure_http_only_and_lax() {
    let cookie = cookies::set(SESSION_COOKIE, "value", Duration::from_secs(60)).unwrap();
    assert_eq!(
        cookie.to_str().unwrap(),
        "__Host-board_session=value; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=60"
    );
    assert_eq!(
        cookies::clear(TRANSACTION_COOKIE).to_str().unwrap(),
        "__Host-board_sign_in=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0"
    );
    let mut headers = HeaderMap::new();
    let id = SessionId::generate().unwrap();
    headers.append(header::COOKIE, HeaderValue::from_static("theme=dark"));
    headers.append(
        header::COOKIE,
        HeaderValue::from_str(&format!("other=1; {SESSION_COOKIE}={}", id.as_str())).unwrap(),
    );
    assert_eq!(cookies::session_id(&headers), Some(id));
    headers.insert(
        header::COOKIE,
        HeaderValue::from_static("__Host-board_session=not-a-session"),
    );
    assert_eq!(cookies::session_id(&headers), None);
}

// ---------------------------------------------------------------- discovery

fn issuer() -> OidcIssuerUrl {
    OidcIssuerUrl::parse(ISSUER).unwrap()
}

fn discovery(overrides: Value) -> Vec<u8> {
    let mut document = json!({
        "issuer": ISSUER,
        "authorization_endpoint": "https://issuer.example.invalid/authorize",
        "token_endpoint": "https://issuer.example.invalid/token",
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
    });
    for (key, value) in overrides.as_object().unwrap() {
        document[key] = value.clone();
    }
    serde_json::to_vec(&document).unwrap()
}

#[test]
fn discovery_refuses_an_idp_without_s256() {
    for methods in [json!([]), json!(["plain"])] {
        let error = ProviderMetadata::from_document(
            &issuer(),
            &discovery(json!({"code_challenge_methods_supported": methods})),
            None,
        );
        assert!(matches!(error, Err(ProviderError::PkceS256)));
    }
    let document = discovery(json!({}));
    let mut without = serde_json::from_slice::<Value>(&document).unwrap();
    without
        .as_object_mut()
        .unwrap()
        .remove("code_challenge_methods_supported");
    assert!(matches!(
        ProviderMetadata::from_document(&issuer(), &serde_json::to_vec(&without).unwrap(), None),
        Err(ProviderError::PkceS256)
    ));
}

#[test]
fn discovery_picks_the_client_authentication_method() {
    let pick = |methods: Value| {
        ProviderMetadata::from_document(
            &issuer(),
            &discovery(json!({"token_endpoint_auth_methods_supported": methods})),
            None,
        )
        .map(|m| m.client_authentication())
    };
    assert_eq!(
        pick(json!(["client_secret_post", "client_secret_basic"])).unwrap(),
        ClientAuthentication::Basic
    );
    assert_eq!(pick(json!(["client_secret_post"])).unwrap(), ClientAuthentication::Post);
    assert!(matches!(
        pick(json!(["private_key_jwt"])),
        Err(ProviderError::ClientAuthentication)
    ));
    let defaulted = ProviderMetadata::from_document(&issuer(), &discovery(json!({})), None).unwrap();
    assert_eq!(defaulted.client_authentication(), ClientAuthentication::Basic);
}

#[test]
fn a_configured_client_authentication_must_be_advertised() {
    let pick = |advertised: Value, preferred: ClientAuthentication| {
        ProviderMetadata::from_document(
            &issuer(),
            &discovery(json!({"token_endpoint_auth_methods_supported": advertised})),
            Some(preferred),
        )
        .map(|m| m.client_authentication())
    };
    // A client registered for client_secret_post stays on it although the IdP also offers Basic.
    assert_eq!(
        pick(
            json!(["client_secret_basic", "client_secret_post"]),
            ClientAuthentication::Post
        )
        .unwrap(),
        ClientAuthentication::Post
    );
    assert_eq!(
        pick(
            json!(["client_secret_basic", "client_secret_post"]),
            ClientAuthentication::Basic
        )
        .unwrap(),
        ClientAuthentication::Basic
    );
    assert!(matches!(
        pick(json!(["client_secret_basic"]), ClientAuthentication::Post),
        Err(ProviderError::ClientAuthenticationUnsupported("client_secret_post"))
    ));
    // An IdP that lists nothing defaults to Basic, so Post cannot be assumed.
    assert!(matches!(
        ProviderMetadata::from_document(&issuer(), &discovery(json!({})), Some(ClientAuthentication::Post)),
        Err(ProviderError::ClientAuthenticationUnsupported("client_secret_post"))
    ));
}

#[test]
fn the_token_auth_method_is_an_optional_setting() {
    let vars = [
        (PUBLIC_URL, "https://board.example.com"),
        (CLIENT_ID, CLIENT),
        (CLIENT_SECRET_FILE, "/run/secret"),
    ];
    let parse = |method: Option<&str>| {
        let mut vars = vars.to_vec();
        if let Some(method) = method {
            vars.push((TOKEN_AUTH_METHOD, method));
        }
        SignInConfig::from_env(&env(&vars)).map(|config| config.unwrap().token_auth_method)
    };
    assert_eq!(parse(None), Ok(None));
    assert_eq!(parse(Some("client_secret_post")), Ok(Some(ClientAuthentication::Post)));
    assert_eq!(
        parse(Some("client_secret_basic")),
        Ok(Some(ClientAuthentication::Basic))
    );
    assert_eq!(parse(Some("private_key_jwt")), Err(SignInConfigError::TokenAuthMethod));
}

#[test]
fn discovery_requests_only_advertised_scopes() {
    let metadata = ProviderMetadata::from_document(&issuer(), &discovery(json!({})), None).unwrap();
    assert_eq!(metadata.scope(), "openid");
    let metadata = ProviderMetadata::from_document(
        &issuer(),
        &discovery(json!({"scopes_supported": ["email", "openid", "groups"]})),
        None,
    )
    .unwrap();
    assert_eq!(metadata.scope(), "openid email");
    assert!(matches!(
        ProviderMetadata::from_document(&issuer(), &discovery(json!({"scopes_supported": ["profile"]})), None),
        Err(ProviderError::OpenIdScope)
    ));
}

#[test]
fn discovery_rejects_a_foreign_issuer_and_insecure_endpoints() {
    assert!(matches!(
        ProviderMetadata::from_document(
            &issuer(),
            &discovery(json!({"issuer": "https://other.example.invalid"})),
            None
        ),
        Err(ProviderError::IssuerMismatch)
    ));
    assert!(matches!(
        ProviderMetadata::from_document(
            &issuer(),
            &discovery(json!({"token_endpoint": "http://idp.example.invalid/token"})),
            None
        ),
        Err(ProviderError::Endpoint("token_endpoint"))
    ));
    assert!(matches!(
        ProviderMetadata::from_document(
            &issuer(),
            &discovery(json!({"response_types_supported": ["id_token"]})),
            None
        ),
        Err(ProviderError::CodeFlow)
    ));
}

// ---------------------------------------------------------------- token signing

struct Keys {
    encoding: EncodingKey,
    jwks: JwkSet,
}

fn keys() -> Keys {
    let private = RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
    let public = private.to_public_key();
    let jwks = serde_json::from_value(json!({"keys":[{
        "kty":"RSA","alg":"RS256","kid":"sign-in","use":"sig","key_ops":["verify"],
        "n":URL_SAFE_NO_PAD.encode(public.n().to_bytes_be()),"e":URL_SAFE_NO_PAD.encode(public.e().to_bytes_be())
    }]}))
    .unwrap();
    Keys {
        encoding: EncodingKey::from_rsa_der(private.to_pkcs1_der().unwrap().as_bytes()),
        jwks,
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn mint(keys: &Keys, claims: Value) -> String {
    mint_without(keys, claims, &[])
}

/// A token signed as usual but with the named claims left out, as a lax IdP might issue it.
fn mint_without(keys: &Keys, claims: Value, omitted: &[&str]) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("sign-in".into());
    let mut claims = claims.as_object().unwrap().clone();
    claims.entry("iss").or_insert(json!(ISSUER));
    claims.entry("iat").or_insert(json!(now()));
    claims.entry("exp").or_insert(json!(now() + 300));
    for name in omitted {
        claims.remove(*name);
    }
    encode(&header, &claims, &keys.encoding).unwrap()
}

#[tokio::test]
async fn an_id_token_yields_the_caller_id_of_a_bearer_for_the_same_subject() {
    let keys = keys();
    let tenant = AudienceAccount::try_new(TENANT).unwrap();
    let bearers = JwksOidcVerifier::with_static_jwks(issuer(), vec![BEARER_AUDIENCE.into()], keys.jwks.clone());
    let id_tokens = JwksOidcVerifier::with_static_jwks(issuer(), vec![CLIENT.into()], keys.jwks.clone());
    let bearer = mint(&keys, json!({"sub": "person-1", "aud": BEARER_AUDIENCE}));
    let id_token = mint(&keys, json!({"sub": "person-1", "aud": CLIENT, "nonce": "n"}));
    let from_bearer = bearers
        .verify(&BearerToken::new(bearer.as_str()), &tenant)
        .await
        .unwrap();
    let from_id_token = id_tokens
        .verify(&BearerToken::new(id_token.as_str()), &tenant)
        .await
        .unwrap();
    assert_eq!(from_bearer.claims().caller_id, from_id_token.claims().caller_id);
    // Each verifier holds its own audience, so neither credential passes as the other.
    assert!(
        id_tokens
            .verify(&BearerToken::new(bearer.as_str()), &tenant)
            .await
            .is_err()
    );
    assert!(
        bearers
            .verify(&BearerToken::new(id_token.as_str()), &tenant)
            .await
            .is_err()
    );
}

// ---------------------------------------------------------------- the flow against a fake IdP

#[derive(Clone)]
struct Grant {
    nonce: String,
    challenge: String,
    redirect_uri: String,
}

#[derive(Default)]
struct IdpState {
    grants: HashMap<String, Grant>,
    nonce_override: Option<String>,
    subject: String,
    /// Claims to add to or replace in the ID token the IdP issues.
    claim_overrides: serde_json::Map<String, Value>,
    /// Claims to leave out of it.
    omitted_claims: Vec<&'static str>,
}

struct FakeIdp {
    keys: Keys,
    state: Mutex<IdpState>,
}

async fn token_endpoint(State(idp): State<Arc<FakeIdp>>, headers: HeaderMap, body: String) -> (StatusCode, String) {
    let form: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
    let expected = {
        let encode = |value: &str| url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>();
        format!(
            "Basic {}",
            STANDARD.encode(format!("{}:{}", encode(CLIENT), encode(SECRET)))
        )
    };
    if headers.get(header::AUTHORIZATION).and_then(|h| h.to_str().ok()) != Some(expected.as_str()) {
        return (StatusCode::UNAUTHORIZED, r#"{"error":"invalid_client"}"#.into());
    }
    let mut state = idp.state.lock().unwrap();
    let Some(grant) = form.get("code").and_then(|code| state.grants.remove(code)) else {
        return (StatusCode::BAD_REQUEST, r#"{"error":"invalid_grant"}"#.into());
    };
    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
    if form.get("grant_type").map(String::as_str) != Some("authorization_code")
        || form.get("redirect_uri") != Some(&grant.redirect_uri)
        || URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != grant.challenge
    {
        return (StatusCode::BAD_REQUEST, r#"{"error":"invalid_grant"}"#.into());
    }
    let nonce = state.nonce_override.clone().unwrap_or(grant.nonce);
    let mut claims =
        json!({"sub": state.subject, "aud": CLIENT, "azp": CLIENT, "nonce": nonce, "preferred_username": "ada"});
    claims.as_object_mut().unwrap().extend(state.claim_overrides.clone());
    let id_token = mint_without(&idp.keys, claims, &state.omitted_claims);
    (
        StatusCode::OK,
        json!({"access_token": "opaque", "token_type": "Bearer", "id_token": id_token}).to_string(),
    )
}

struct Harness {
    _nats: Server,
    js: async_nats::jetstream::Context,
    board: String,
    idp: Arc<FakeIdp>,
    provider: ProviderMetadata,
    readiness: SignInReadiness,
    sessions: BrowserSessions,
    http: reqwest::Client,
}

struct Authorization {
    binding_cookie: String,
    state: String,
    code: String,
}

fn set_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(&format!("{name}=")))
}

/// The binding cookie a transaction set, whatever its per-transaction name.
fn transaction_set_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| {
            value
                .strip_prefix(TRANSACTION_COOKIE)
                .is_some_and(|rest| rest.starts_with(['-', '=']))
        })
}

fn cookie_pair(set_cookie: &str) -> String {
    set_cookie.split(';').next().unwrap().to_owned()
}

fn public_authentication(origin: &str) -> PublicDashboardAuthentication {
    SignInConfig::from_env(&env(&[
        (PUBLIC_URL, origin),
        (CLIENT_ID, CLIENT),
        (CLIENT_SECRET_FILE, "/run/secrets/board-oidc"),
    ]))
    .unwrap()
    .unwrap()
    .dashboard_authentication(ISSUER)
    .unwrap()
    .public_view()
}

impl Harness {
    async fn start() -> Self {
        let harness = Self::pending().await;
        harness.become_ready().await;
        harness
    }

    /// Board serving with sign-in configured but not yet able to reach the IdP or the session store.
    async fn pending() -> Self {
        let nats = Server::start().await;
        let js = nats.jetstream().await;
        let idp = Arc::new(FakeIdp {
            keys: keys(),
            state: Mutex::new(IdpState {
                subject: "person-1".into(),
                ..Default::default()
            }),
        });
        let idp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let idp_base = format!("http://{}", idp_listener.local_addr().unwrap());
        let idp_router = Router::new()
            .route("/token", post(token_endpoint))
            .with_state(idp.clone());
        tokio::spawn(async move { axum::serve(idp_listener, idp_router).await });
        let provider = ProviderMetadata::from_document(
            &issuer(),
            &discovery(json!({
                "authorization_endpoint": format!("{idp_base}/authorize"),
                "token_endpoint": format!("{idp_base}/token"),
                "scopes_supported": ["openid", "profile", "email"],
            })),
            None,
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let board = format!("http://{}", listener.local_addr().unwrap());
        let readiness = SignInReadiness::pending(PublicUrl::parse(&board).unwrap());
        let sessions = BrowserSessions::open(&js, ISSUER, TENANT).await.unwrap();
        let app = BrowserRoutes::SignIn(readiness.clone()).mount_with_public_authentication(
            Router::new()
                .route("/write", post(async || "written"))
                .route("/read", get(async || "read")),
            Some(public_authentication(&board)),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            _nats: nats,
            js,
            board,
            idp,
            provider,
            readiness,
            sessions,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }

    fn setup(&self) -> SignInSetup {
        SignInSetup {
            public_url: PublicUrl::parse(&self.board).unwrap(),
            client_id: ClientId::parse(CLIENT).unwrap(),
            client_secret: ClientSecret::parse(SECRET).unwrap(),
            session_lifetime: SessionLifetime::default(),
            issuer: issuer(),
            provider: self.provider.clone(),
            id_tokens: Arc::new(JwksOidcVerifier::with_static_jwks(
                issuer(),
                vec![CLIENT.into()],
                self.idp.keys.jwks.clone(),
            )),
            tenant: AudienceAccount::try_new(TENANT).unwrap(),
            http: http_client().unwrap(),
        }
    }

    async fn connect(&self) -> Result<BrowserSignIn, SetupError> {
        BrowserSignIn::open(&self.js, self.setup())
            .await
            .map_err(SetupError::Transient)
    }

    async fn become_ready(&self) {
        self.readiness.set(Arc::new(self.connect().await.unwrap()));
    }

    /// Starts sign-in and plays the IdP's authorization endpoint: it records the grant and issues a code.
    async fn authorize(&self, return_to: &str) -> Authorization {
        let response = self
            .http
            .get(format!("{}/auth/login", self.board))
            .query(&[("return_to", return_to)])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let transaction = transaction_set_cookie(response.headers()).unwrap();
        assert!(transaction.ends_with("; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=600"));
        let location = url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let query: HashMap<String, String> = location.query_pairs().into_owned().collect();
        assert_eq!(query["response_type"], "code");
        assert_eq!(query["client_id"], CLIENT);
        assert_eq!(query["scope"], "openid profile email");
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(query["redirect_uri"], format!("{}/auth/callback", self.board));
        assert!(!location.as_str().contains("code_verifier"));
        let code = OAuthState::generate().unwrap().expose().to_owned();
        self.idp.state.lock().unwrap().grants.insert(
            code.clone(),
            Grant {
                nonce: query["nonce"].clone(),
                challenge: query["code_challenge"].clone(),
                redirect_uri: query["redirect_uri"].clone(),
            },
        );
        Authorization {
            binding_cookie: cookie_pair(transaction),
            state: query["state"].clone(),
            code,
        }
    }

    async fn callback(&self, cookie: Option<&str>, code: &str, state: &str) -> reqwest::Response {
        let mut request = self
            .http
            .get(format!("{}/auth/callback", self.board))
            .query(&[("code", code), ("state", state)]);
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        request.send().await.unwrap()
    }

    async fn sign_in(&self) -> String {
        let authorization = self.authorize("/board").await;
        let response = self
            .callback(
                Some(&authorization.binding_cookie),
                &authorization.code,
                &authorization.state,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        cookie_pair(set_cookie(response.headers(), SESSION_COOKIE).unwrap())
    }

    /// The keys of the sessions bucket, split into live-looking session keys and replacement markers.
    async fn bucket_keys(&self) -> (Vec<String>, Vec<String>) {
        let kv = self
            ._nats
            .jetstream()
            .await
            .get_key_value(SESSIONS_BUCKET)
            .await
            .unwrap();
        let keys: Vec<String> = kv.keys().await.unwrap().try_collect().await.unwrap();
        keys.into_iter().partition(|key| !key.starts_with(REPLACED_KEY_PREFIX))
    }

    async fn session(&self, cookie: &str) -> reqwest::Response {
        self.http
            .get(format!("{}/auth/session", self.board))
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn sign_in_establishes_a_session_that_logout_ends() {
    let harness = Harness::start().await;
    let authorization = harness.authorize("/board/inspect?board=brd_1").await;
    let response = harness
        .callback(
            Some(&authorization.binding_cookie),
            &authorization.code,
            &authorization.state,
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], "/board/inspect?board=brd_1");
    assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
    let session_cookie = set_cookie(response.headers(), SESSION_COOKIE).unwrap();
    assert_eq!(
        &session_cookie[session_cookie.find(';').unwrap()..],
        "; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=28800"
    );
    // The transaction is spent, and so is the cookie that belonged to it.
    let spent = cookies::transaction_name(&OAuthState::parse(&authorization.state).unwrap());
    assert!(set_cookie(response.headers(), &spent).unwrap().ends_with("Max-Age=0"));
    let cookie = cookie_pair(session_cookie);

    let session = harness.session(&cookie).await;
    assert_eq!(session.status(), StatusCode::OK);
    let view: Value = session.json().await.unwrap();
    assert_eq!(view["issuer"], ISSUER);
    assert_eq!(view["subject"], "person-1");
    assert_eq!(view["displayName"], "ada");
    assert!(view.get("idToken").is_none() && view.get("accessToken").is_none());

    let id = SessionId::parse(cookie.split_once('=').unwrap().1).unwrap();
    assert_eq!(view["sessionTag"], id.tag());
    let identity = harness.sessions.resolve(&id).await.unwrap().unwrap();
    let tenant = AudienceAccount::try_new(TENANT).unwrap();
    let bearers =
        JwksOidcVerifier::with_static_jwks(issuer(), vec![BEARER_AUDIENCE.into()], harness.idp.keys.jwks.clone());
    let bearer = mint(&harness.idp.keys, json!({"sub": "person-1", "aud": BEARER_AUDIENCE}));
    let from_bearer = bearers
        .verify(&BearerToken::new(bearer.as_str()), &tenant)
        .await
        .unwrap();
    assert_eq!(identity.caller_id, from_bearer.claims().caller_id.as_str());

    let logout = |origin: Option<String>| {
        let mut request = harness
            .http
            .post(format!("{}/auth/logout", harness.board))
            .header(header::COOKIE, &cookie);
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        request.send()
    };
    assert_eq!(logout(None).await.unwrap().status(), StatusCode::FORBIDDEN);
    assert_eq!(
        logout(Some("https://evil.example".into())).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(harness.session(&cookie).await.status(), StatusCode::OK);
    let response = logout(Some(harness.board.clone())).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(harness.session(&cookie).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(harness.sessions.resolve(&id).await.unwrap(), None);
}

#[tokio::test]
async fn logout_leaves_the_cookie_alone_and_a_page_for_another_session_cannot_end_it() {
    let harness = Harness::start().await;
    let first = harness.sign_in().await;
    let id = |cookie: &str| SessionId::parse(cookie.split_once('=').unwrap().1).unwrap();
    let first_id = id(&first);
    let logout = |cookie: &str, tag: Option<String>| {
        let mut request = harness
            .http
            .post(format!("{}/auth/logout", harness.board))
            .header(header::ORIGIN, &harness.board)
            .header(header::COOKIE, cookie);
        if let Some(tag) = tag {
            request = request.header("board-session", tag);
        }
        request.send()
    };
    // Another tab signs in as someone else, so the cookie now names a session this page never showed.
    let second = harness.sign_in().await;
    let second_id = id(&second);
    let stale = logout(&second, Some(first_id.tag())).await.unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(harness.session(&second).await.status(), StatusCode::OK);
    assert!(harness.sessions.resolve(&second_id).await.unwrap().is_some());

    // The page that does show the session ends it. The response never clears the cookie, because by the time it
    // arrives another tab may have set a newer one.
    let response = logout(&second, Some(second_id.tag())).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(response.headers().get(header::SET_COOKIE).is_none());
    assert_eq!(harness.session(&second).await.status(), StatusCode::UNAUTHORIZED);
    assert!(harness.sessions.resolve(&first_id).await.unwrap().is_some());
}

#[tokio::test]
async fn two_tabs_of_one_browser_can_both_finish_signing_in() {
    let harness = Harness::start().await;
    // Neither tab holds a cookie yet, as on a first visit.
    let first = harness.authorize("/board").await;
    let second = harness.authorize("/board/inspect").await;
    assert_ne!(first.binding_cookie, second.binding_cookie);
    // The browser sends every cookie it holds, so each callback carries both bindings.
    let jar = format!("{}; {}", first.binding_cookie, second.binding_cookie);

    let response = harness.callback(Some(&jar), &first.code, &first.state).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], "/board");
    let spent = cookies::transaction_name(&OAuthState::parse(&first.state).unwrap());
    assert!(set_cookie(response.headers(), &spent).unwrap().ends_with("Max-Age=0"));

    let response = harness.callback(Some(&jar), &second.code, &second.state).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], "/board/inspect");
}

#[tokio::test]
async fn head_requests_neither_start_nor_spend_a_sign_in() {
    let harness = Harness::start().await;
    let head = |path: &str, query: &[(&str, &str)], cookie: Option<&str>| {
        let mut request = harness.http.head(format!("{}{path}", harness.board)).query(query);
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        request.send()
    };
    let response = head("/auth/login", &[], None).await.unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(response.headers()[header::ALLOW], "GET");
    assert!(response.headers().get(header::LOCATION).is_none());
    assert!(response.headers().get(header::SET_COOKIE).is_none());

    // A HEAD on the callback leaves the transaction for the GET the browser actually makes.
    let authorization = harness.authorize("/board").await;
    let response = head(
        "/auth/callback",
        &[("code", &authorization.code), ("state", &authorization.state)],
        Some(&authorization.binding_cookie),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(response.headers().get(header::SET_COOKIE).is_none());
    let response = harness
        .callback(
            Some(&authorization.binding_cookie),
            &authorization.code,
            &authorization.state,
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn a_binding_cookie_only_serves_its_own_transaction() {
    let harness = Harness::start().await;
    let first = harness.authorize("/board").await;
    let second = harness.authorize("/board").await;
    let response = harness
        .callback(Some(&first.binding_cookie), &second.code, &second.state)
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(set_cookie(response.headers(), SESSION_COOKIE).is_none());
}

#[tokio::test]
async fn a_state_completes_sign_in_only_once() {
    let harness = Harness::start().await;
    let authorization = harness.authorize("/board").await;
    let first = harness
        .callback(
            Some(&authorization.binding_cookie),
            &authorization.code,
            &authorization.state,
        )
        .await;
    assert_eq!(first.status(), StatusCode::SEE_OTHER);
    // A replayed callback carries a fresh code so only the state can refuse it.
    let fresh = OAuthState::generate().unwrap().expose().to_owned();
    let grant = Grant {
        nonce: String::new(),
        challenge: String::new(),
        redirect_uri: String::new(),
    };
    harness.idp.state.lock().unwrap().grants.insert(fresh.clone(), grant);
    let replay = harness
        .callback(Some(&authorization.binding_cookie), &fresh, &authorization.state)
        .await;
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
    assert!(set_cookie(replay.headers(), SESSION_COOKIE).is_none());
}

#[tokio::test]
async fn the_callback_requires_the_browser_that_started_sign_in() {
    let harness = Harness::start().await;
    let authorization = harness.authorize("/board").await;
    let missing = harness.callback(None, &authorization.code, &authorization.state).await;
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
    assert!(set_cookie(missing.headers(), SESSION_COOKIE).is_none());
    // The failed attempt consumed the state, so the original browser cannot finish it either.
    let original = harness
        .callback(
            Some(&authorization.binding_cookie),
            &authorization.code,
            &authorization.state,
        )
        .await;
    assert_eq!(original.status(), StatusCode::BAD_REQUEST);

    let authorization = harness.authorize("/board").await;
    let attacker = harness.authorize("/board").await;
    let swapped = harness
        .callback(
            Some(&attacker.binding_cookie),
            &authorization.code,
            &authorization.state,
        )
        .await;
    assert_eq!(swapped.status(), StatusCode::BAD_REQUEST);
    assert!(set_cookie(swapped.headers(), SESSION_COOKIE).is_none());
}

#[tokio::test]
async fn the_callback_rejects_an_id_token_with_another_nonce() {
    let harness = Harness::start().await;
    harness.idp.state.lock().unwrap().nonce_override = Some(Nonce::generate().unwrap().expose().to_owned());
    let authorization = harness.authorize("/board").await;
    let response = harness
        .callback(
            Some(&authorization.binding_cookie),
            &authorization.code,
            &authorization.state,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(set_cookie(response.headers(), SESSION_COOKIE).is_none());
}

#[tokio::test]
async fn the_callback_needs_the_issuer_and_the_client_as_audience_in_the_id_token() {
    let harness = Harness::start().await;
    let attempt = async |overrides: Value, omitted: &[&'static str]| {
        {
            let mut idp = harness.idp.state.lock().unwrap();
            idp.claim_overrides = overrides.as_object().unwrap().clone();
            idp.omitted_claims = omitted.to_vec();
        }
        let authorization = harness.authorize("/board").await;
        let response = harness
            .callback(
                Some(&authorization.binding_cookie),
                &authorization.code,
                &authorization.state,
            )
            .await;
        (
            response.status(),
            set_cookie(response.headers(), SESSION_COOKIE).is_none(),
        )
    };
    for (overrides, omitted) in [
        (json!({}), vec!["aud"]),
        (json!({}), vec!["iss"]),
        (json!({"aud": "another-client"}), vec![]),
        (json!({"aud": ["another-client"]}), vec![]),
        (json!({"iss": "https://other.example.invalid"}), vec![]),
    ] {
        let (status, no_session) = attempt(overrides.clone(), &omitted).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{overrides} without {omitted:?}");
        assert!(no_session, "{overrides} without {omitted:?}");
    }
    // The audience may be a list that includes the client.
    let (status, no_session) = attempt(json!({"aud": ["another-client", CLIENT]}), &[]).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(!no_session);
}

#[tokio::test]
async fn the_callback_fails_closed_without_echoing_the_idp() {
    let harness = Harness::start().await;
    let authorization = harness.authorize("/board").await;
    let response = harness
        .http
        .get(format!("{}/auth/callback", harness.board))
        .query(&[
            ("error", "access_denied"),
            ("error_description", "<script>alert(1)</script>"),
            ("state", authorization.state.as_str()),
        ])
        .header(header::COOKIE, &authorization.binding_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response.text().await.unwrap();
    assert!(!body.contains("script") && !body.contains("access_denied"));

    // A code the IdP refuses to redeem is a failed sign-in too.
    let authorization = harness.authorize("/board").await;
    let response = harness
        .callback(
            Some(&authorization.binding_cookie),
            "unknown-code",
            &authorization.state,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(!response.text().await.unwrap().contains("invalid_grant"));
}

#[tokio::test]
async fn cookie_authenticated_writes_need_the_public_origin() {
    let harness = Harness::start().await;
    let cookie = harness.sign_in().await;
    let write = |origin: Option<&str>, authorization: Option<&str>, cookie: Option<&str>| {
        let mut request = harness.http.post(format!("{}/write", harness.board));
        if let Some(origin) = origin {
            request = request.header(header::ORIGIN, origin);
        }
        if let Some(authorization) = authorization {
            request = request.header(header::AUTHORIZATION, authorization);
        }
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        request.send()
    };
    let status = |response: reqwest::Result<reqwest::Response>| response.unwrap().status();
    assert_eq!(status(write(None, None, Some(&cookie)).await), StatusCode::FORBIDDEN);
    assert_eq!(
        status(write(Some("null"), None, Some(&cookie)).await),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(write(Some("https://evil.example"), None, Some(&cookie)).await),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(write(Some(&harness.board), None, Some(&cookie)).await),
        StatusCode::OK
    );
    // A bearer request is not ambient authority, and neither is a request without the cookie.
    assert_eq!(
        status(write(None, Some("Bearer token"), Some(&cookie)).await),
        StatusCode::OK
    );
    assert_eq!(status(write(None, None, None).await), StatusCode::OK);
    let read = harness
        .http
        .get(format!("{}/read", harness.board))
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    assert!(read.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
}

#[tokio::test]
async fn expired_transactions_and_sessions_are_refused() {
    let nats = Server::start().await;
    let js = nats.jetstream().await;
    let transactions = Transactions::open(&js).await.unwrap();
    let key = BindingKey::new(&ClientSecret::parse(SECRET).unwrap()).unwrap();
    let pending = |expires_at_ms| PendingSignIn {
        binding_digest: key.digest(&BrowserBinding::generate().unwrap()),
        verifier: CodeVerifier::generate().unwrap(),
        nonce: Nonce::generate().unwrap(),
        return_to: ReturnTo::default(),
        expires_at_ms,
    };
    let expired = OAuthState::generate().unwrap();
    transactions
        .begin(&expired, &pending(store::now_ms().unwrap() - 1))
        .await
        .unwrap();
    assert!(transactions.take(&expired).await.unwrap().is_none());
    let live = OAuthState::generate().unwrap();
    transactions
        .begin(&live, &pending(store::after(Duration::from_secs(60)).unwrap()))
        .await
        .unwrap();
    assert!(
        transactions
            .begin(&live, &pending(store::after(Duration::from_secs(60)).unwrap()))
            .await
            .is_err()
    );
    assert!(transactions.take(&live).await.unwrap().is_some());
    assert!(transactions.take(&live).await.unwrap().is_none());

    let sessions = BrowserSessions::open(&js, ISSUER, TENANT).await.unwrap();
    let identity = |expires_at_ms| SessionIdentity {
        issuer: ISSUER.into(),
        subject: "person-1".into(),
        caller_id: "caller".into(),
        display_name: None,
        expires_at_ms,
    };
    let stale = sessions.create(&identity(store::now_ms().unwrap() - 1)).await.unwrap();
    assert_eq!(sessions.resolve(&stale).await.unwrap(), None);
    let fresh = sessions
        .create(&identity(store::after(Duration::from_secs(60)).unwrap()))
        .await
        .unwrap();
    assert_eq!(sessions.resolve(&fresh).await.unwrap().unwrap().subject, "person-1");
    // A session minted for another tenant or issuer resolves to nobody.
    let elsewhere = BrowserSessions::open(&js, ISSUER, "another-tenant").await.unwrap();
    assert_eq!(elsewhere.resolve(&fresh).await.unwrap(), None);
    assert_eq!(sessions.resolve(&SessionId::generate().unwrap()).await.unwrap(), None);
}

#[tokio::test]
async fn a_revocation_that_lost_the_race_says_so() {
    let nats = Server::start().await;
    let js = nats.jetstream().await;
    let sessions = BrowserSessions::open(&js, ISSUER, TENANT).await.unwrap();
    let id = sessions
        .create(&SessionIdentity {
            issuer: ISSUER.into(),
            subject: "person-1".into(),
            caller_id: "caller".into(),
            display_name: None,
            expires_at_ms: store::after(Duration::from_secs(60)).unwrap(),
        })
        .await
        .unwrap();

    // Two callbacks presenting the same cookie both read the live session before either deletes it.
    let first = sessions.observe(&id).await.unwrap();
    let second = sessions.observe(&id).await.unwrap();
    assert_eq!(sessions.revoke_observed(&id, first).await.unwrap(), Revocation::Ended);
    assert_eq!(sessions.revoke_observed(&id, second).await.unwrap(), Revocation::Raced);

    // A session that is simply gone, or never existed, is not a race.
    assert_eq!(sessions.revoke(&id).await.unwrap(), Revocation::Absent);
    assert_eq!(
        sessions.revoke(&SessionId::generate().unwrap()).await.unwrap(),
        Revocation::Absent
    );
}

#[test]
fn replicated_buckets_with_direct_gets_are_refused() {
    assert!(!store::reads_may_be_stale(1, true));
    assert!(!store::reads_may_be_stale(1, false));
    assert!(!store::reads_may_be_stale(3, false));
    assert!(store::reads_may_be_stale(3, true));
    assert!(store::reads_may_be_stale(2, true));
}

#[tokio::test]
async fn a_single_node_bucket_opens_with_the_defaults() {
    let nats = Server::start().await;
    let js = nats.jetstream().await;
    BrowserSessions::open(&js, ISSUER, TENANT).await.unwrap();
    Transactions::open(&js).await.unwrap();
}

fn session_id_of(cookie: &str) -> SessionId {
    SessionId::parse(cookie.split_once('=').unwrap().1).unwrap()
}

#[tokio::test]
async fn a_second_callback_presenting_the_same_cookie_cannot_displace_the_first_sign_in() {
    let harness = Harness::start().await;
    let previous = harness.sign_in().await;
    // Two tabs start signing in while the browser holds the same session.
    let first = harness.authorize("/board").await;
    let second = harness.authorize("/board/inspect").await;

    let response = harness
        .callback(
            Some(&format!("{}; {previous}", first.binding_cookie)),
            &first.code,
            &first.state,
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let winner = cookie_pair(set_cookie(response.headers(), SESSION_COOKIE).unwrap());

    // The browser sent the old cookie with the second callback too.
    let response = harness
        .callback(
            Some(&format!("{}; {previous}", second.binding_cookie)),
            &second.code,
            &second.state,
        )
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert!(set_cookie(response.headers(), SESSION_COOKIE).is_none());

    assert_eq!(harness.session(&winner).await.status(), StatusCode::OK);
    assert_eq!(harness.session(&previous).await.status(), StatusCode::UNAUTHORIZED);
    // The refused sign-in's session was withdrawn: only the winner is left.
    let (sessions, markers) = harness.bucket_keys().await;
    assert_eq!(sessions, vec![session_id_of(&winner).storage_key()]);
    assert_eq!(markers.len(), 1);
}

#[tokio::test]
async fn signing_in_with_a_cookie_logout_already_ended_succeeds() {
    let harness = Harness::start().await;
    let previous = harness.sign_in().await;
    let response = harness
        .http
        .post(format!("{}/auth/logout", harness.board))
        .header(header::COOKIE, &previous)
        .header(header::ORIGIN, &harness.board)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    // Logout leaves the cookie in the browser, so the next sign-in presents the ended session.
    let authorization = harness.authorize("/board").await;
    let response = harness
        .callback(
            Some(&format!("{}; {previous}", authorization.binding_cookie)),
            &authorization.code,
            &authorization.state,
        )
        .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let fresh = cookie_pair(set_cookie(response.headers(), SESSION_COOKIE).unwrap());
    assert_eq!(harness.session(&fresh).await.status(), StatusCode::OK);
    assert!(harness.bucket_keys().await.1.is_empty());
}

#[tokio::test]
async fn signing_in_with_an_unknown_session_cookie_succeeds_and_leaves_no_marker() {
    let harness = Harness::start().await;
    let unknown = format!("{SESSION_COOKIE}={}", SessionId::generate().unwrap().expose());
    for garbage in [unknown.as_str(), &format!("{SESSION_COOKIE}=not-a-session")] {
        let authorization = harness.authorize("/board").await;
        let response = harness
            .callback(
                Some(&format!("{}; {garbage}", authorization.binding_cookie)),
                &authorization.code,
                &authorization.state,
            )
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let fresh = cookie_pair(set_cookie(response.headers(), SESSION_COOKIE).unwrap());
        assert_eq!(harness.session(&fresh).await.status(), StatusCode::OK);
    }
    assert!(harness.bucket_keys().await.1.is_empty());
}

#[tokio::test]
async fn only_one_sign_in_can_replace_a_session() {
    let nats = Server::start().await;
    let js = nats.jetstream().await;
    let sessions = BrowserSessions::open(&js, ISSUER, TENANT).await.unwrap();
    let identity = SessionIdentity {
        issuer: ISSUER.into(),
        subject: "person-1".into(),
        caller_id: "caller".into(),
        display_name: None,
        expires_at_ms: store::after(Duration::from_secs(60)).unwrap(),
    };
    let previous = sessions.create(&identity).await.unwrap();

    assert!(!sessions.is_replaced(&previous).await.unwrap());
    assert_eq!(sessions.replace(&previous).await.unwrap(), Replacement::Proceed);
    assert!(sessions.is_replaced(&previous).await.unwrap());
    assert_eq!(sessions.resolve(&previous).await.unwrap(), None);
    // Ended and replaced: every later sign-in presenting it is refused.
    assert_eq!(sessions.replace(&previous).await.unwrap(), Replacement::AlreadyReplaced);
    assert_eq!(sessions.replace(&previous).await.unwrap(), Replacement::AlreadyReplaced);

    // A session never replaced, live or not, lets a sign-in proceed without leaving a marker.
    let stranger = SessionId::generate().unwrap();
    assert_eq!(sessions.replace(&stranger).await.unwrap(), Replacement::Proceed);
    assert!(!sessions.is_replaced(&stranger).await.unwrap());
}

#[tokio::test]
async fn a_failed_revocation_leaves_no_replacement_marker() {
    let nats = Server::start().await;
    let js = nats.jetstream().await;
    let sessions = BrowserSessions::open(&js, ISSUER, TENANT).await.unwrap();
    let previous = sessions
        .create(&SessionIdentity {
            issuer: ISSUER.into(),
            subject: "person-1".into(),
            caller_id: "caller".into(),
            display_name: None,
            expires_at_ms: store::after(Duration::from_secs(60)).unwrap(),
        })
        .await
        .unwrap();

    let failed = sessions
        .replace_with(&previous, |_| async {
            Err(store::StoreError::Unavailable("broker unavailable".into()))
        })
        .await;
    assert!(matches!(failed, Err(store::StoreError::Unavailable(_))));
    // No successor went out, so once the broker recovers the same cookie may sign in again.
    assert!(!sessions.is_replaced(&previous).await.unwrap());
    assert_eq!(sessions.replace(&previous).await.unwrap(), Replacement::Proceed);
    assert!(sessions.is_replaced(&previous).await.unwrap());
}

#[tokio::test]
async fn well_known_authentication_returns_a_public_projection_and_keeps_the_compatibility_alias() {
    let harness = Harness::pending().await;
    for path in [WELL_KNOWN_AUTHENTICATION_PATH, AUTHENTICATION_CONFIG_PATH] {
        let response = harness
            .http
            .get(format!("{}{path}", harness.board))
            .header(header::COOKIE, "session=ignored")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store", "{path}");
        let value: Value = response.json().await.unwrap();
        assert_eq!(value["kind"], "DashboardAuthentication", "{path}");
        assert_eq!(value["spec"]["methods"][0]["spec"]["clientId"], CLIENT, "{path}");
        assert_eq!(
            value["spec"]["methods"][0]["spec"]["scopes"],
            json!(["openid"]),
            "{path}"
        );
        assert_eq!(value["spec"]["methods"][0]["spec"]["scopeSource"], "required", "{path}");
        assert!(
            value["spec"]["methods"][0]["spec"].get("clientSecretRef").is_none(),
            "{path}"
        );
    }
}

#[tokio::test]
async fn well_known_authentication_reports_the_scopes_sent_at_login() {
    for (advertisement, expected) in [
        (
            json!({"scopes_supported": ["profile", "openid", "email"]}),
            "openid profile email",
        ),
        (
            json!({"scopes_supported": ["email", "groups", "openid"]}),
            "openid email",
        ),
        (json!({}), "openid"),
    ] {
        let mut harness = Harness::pending().await;
        harness.provider = ProviderMetadata::from_document(&issuer(), &discovery(advertisement), None).unwrap();
        harness.become_ready().await;
        let login = harness
            .http
            .get(format!("{}/auth/login", harness.board))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::SEE_OTHER);
        let location = url::Url::parse(login.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let fields: HashMap<String, String> = location.query_pairs().into_owned().collect();
        assert_eq!(fields["scope"], expected);
        let requested: Vec<_> = fields["scope"].split_ascii_whitespace().collect();
        for path in [WELL_KNOWN_AUTHENTICATION_PATH, AUTHENTICATION_CONFIG_PATH] {
            let response = harness
                .http
                .get(format!("{}{path}", harness.board))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let value: Value = response.json().await.unwrap();
            let oidc = &value["spec"]["methods"][0]["spec"];
            assert_eq!(oidc["scopes"], json!(requested), "{path}");
            assert_eq!(oidc["scopeSource"], "effective", "{path}");
        }
    }
}

// ---------------------------------------------------------------- startup while the IdP or session store is down

fn fast_backoff() -> Backoff {
    Backoff {
        initial: Duration::from_millis(1),
        ceiling: Duration::from_millis(2),
    }
}

#[tokio::test]
async fn sign_in_answers_unavailable_until_ready_while_the_rest_of_board_serves() {
    let harness = Harness::pending().await;
    for (method, path) in [
        (reqwest::Method::GET, "/auth/login"),
        (reqwest::Method::HEAD, "/auth/login"),
        (reqwest::Method::GET, "/auth/callback?code=c&state=s"),
        (reqwest::Method::HEAD, "/auth/callback"),
        (reqwest::Method::GET, "/auth/session"),
        (reqwest::Method::POST, "/auth/logout"),
    ] {
        let response = harness
            .http
            .request(method.clone(), format!("{}{path}", harness.board))
            .header(header::ORIGIN, &harness.board)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{method} {path}");
        assert_eq!(response.headers()[header::RETRY_AFTER], "5", "{method} {path}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store", "{method} {path}");
    }
    let read = harness
        .http
        .get(format!("{}/read", harness.board))
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    let bearer_write = harness
        .http
        .post(format!("{}/write", harness.board))
        .header(header::AUTHORIZATION, "Bearer token")
        .send()
        .await
        .unwrap();
    assert_eq!(bearer_write.status(), StatusCode::OK);
    // The cross-origin guard needs only the configured origin, so it holds while sign-in is pending.
    let cookie_write = harness
        .http
        .post(format!("{}/write", harness.board))
        .header(header::COOKIE, format!("{SESSION_COOKIE}=whatever"))
        .header(header::ORIGIN, "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(cookie_write.status(), StatusCode::FORBIDDEN);

    harness.become_ready().await;
    let cookie = harness.sign_in().await;
    assert_eq!(harness.session(&cookie).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_session_cookie_is_refused_while_sign_in_is_pending() {
    let harness = Harness::pending().await;
    let store = Store::open(harness.js.clone()).await.unwrap();
    let bearers =
        JwksOidcVerifier::with_static_jwks(issuer(), vec![BEARER_AUDIENCE.into()], harness.idp.keys.jwks.clone());
    // Nothing listens on the discard port, so a cookie that resolves stops at the membership check.
    let auth = TenantAuthority::with_verifier(Arc::new(bearers), TENANT, "http://127.0.0.1:9", "graph".into())
        .unwrap()
        .with_browser_sign_in(harness.readiness.clone());
    let live = harness
        .sessions
        .create(&SessionIdentity {
            issuer: ISSUER.into(),
            subject: "person-1".into(),
            caller_id: "caller-1".into(),
            display_name: None,
            expires_at_ms: store::after(Duration::from_secs(600)).unwrap(),
        })
        .await
        .unwrap();

    let refused = auth.session_caller(&store, "", &live, None).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::Unavailable);
    assert!(format!("{refused:?}").contains("browser sign-in unavailable"));

    harness.become_ready().await;
    let resolved = auth.session_caller(&store, "", &live, None).await.unwrap_err();
    assert!(format!("{resolved:?}").contains("membership service unavailable"));
    let unknown = auth
        .session_caller(&store, "", &SessionId::generate().unwrap(), None)
        .await
        .unwrap_err();
    assert_eq!(unknown.code, ErrorCode::Unauthenticated);
}

#[tokio::test]
async fn sign_in_becomes_ready_once_the_idp_and_session_store_answer() {
    let harness = Harness::pending().await;
    let attempts = AtomicU32::new(0);
    let connect = || async {
        if attempts.fetch_add(1, Ordering::SeqCst) < 2 {
            return Err(SetupError::Transient(anyhow::anyhow!("IdP unreachable")));
        }
        harness.connect().await
    };
    tokio::time::timeout(
        Duration::from_secs(10),
        until_ready(&harness.readiness, fast_backoff(), connect),
    )
    .await
    .expect("sign-in must become ready once connecting succeeds");
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert!(harness.readiness.get().is_some());
    let cookie = harness.sign_in().await;
    assert_eq!(harness.session(&cookie).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn unusable_idp_metadata_stops_the_attempts_and_leaves_sign_in_unavailable() {
    let harness = Harness::pending().await;
    let attempts = AtomicU32::new(0);
    // A second attempt fails the test at once: a loop that kept going would never yield, so a timeout alone would hang.
    let connect = || async {
        let attempt = attempts.fetch_add(1, Ordering::SeqCst);
        assert_eq!(attempt, 0, "a permanent failure must end the attempts");
        Err(SetupError::from(ProviderError::IssuerMismatch))
    };
    tokio::time::timeout(
        Duration::from_secs(10),
        until_ready(&harness.readiness, fast_backoff(), connect),
    )
    .await
    .expect("a permanent failure must end the attempts");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(harness.readiness.get().is_none());
    let session = harness
        .http
        .get(format!("{}/auth/session", harness.board))
        .send()
        .await
        .unwrap();
    assert_eq!(session.status(), StatusCode::SERVICE_UNAVAILABLE);
}

/// A loopback IdP that serves discovery, and serves its key set only once `keys_served` is set.
struct KeyOutageIdp {
    issuer: OidcIssuerUrl,
    keys_served: Arc<AtomicBool>,
    key_requests: Arc<AtomicU32>,
}

impl KeyOutageIdp {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let keys_served = Arc::new(AtomicBool::new(false));
        let key_requests = Arc::new(AtomicU32::new(0));
        let document = discovery(json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "jwks_uri": format!("{base}/jwks"),
        }));
        let jwks = serde_json::to_string(&keys().jwks).unwrap();
        let (served, requests) = (keys_served.clone(), key_requests.clone());
        let router = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(move || async move { (StatusCode::OK, document) }),
            )
            .route(
                "/jwks",
                get(move || async move {
                    requests.fetch_add(1, Ordering::SeqCst);
                    if served.load(Ordering::SeqCst) {
                        (StatusCode::OK, jwks)
                    } else {
                        (StatusCode::SERVICE_UNAVAILABLE, String::new())
                    }
                }),
            );
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self {
            issuer: OidcIssuerUrl::loopback_for_test(base),
            keys_served,
            key_requests,
        }
    }
}

#[tokio::test]
async fn sign_in_stays_pending_until_the_idp_key_set_loads() {
    let nats = Server::start().await;
    let js = nats.jetstream().await;
    let idp = KeyOutageIdp::start().await;
    let secret_dir = tempfile::tempdir().unwrap();
    let client_secret_file = secret_dir.path().join("client-secret");
    tokio::fs::write(&client_secret_file, SECRET).await.unwrap();
    let config = SignInConfig {
        public_url: PublicUrl::parse("https://board.example.com").unwrap(),
        client_id: ClientId::parse(CLIENT).unwrap(),
        client_secret_file,
        session_lifetime: SessionLifetime::default(),
        token_auth_method: None,
    };
    let prepared = PreparedSignIn::prepare_for(config, idp.issuer.clone(), TENANT)
        .await
        .unwrap();
    let readiness = prepared.readiness();
    let attempts = AtomicU32::new(0);
    let connect = || async {
        let attempt = attempts.fetch_add(1, Ordering::SeqCst);
        let result = prepared.connect(&js).await;
        if attempt < 2 {
            assert!(
                matches!(result, Err(SetupError::Transient(_))),
                "an unreachable key set must be retried"
            );
            assert!(
                readiness.get().is_none(),
                "sign-in must stay pending without the key set"
            );
        }
        if attempt == 1 {
            idp.keys_served.store(true, Ordering::SeqCst);
        }
        result
    };
    tokio::time::timeout(
        Duration::from_secs(10),
        until_ready(&readiness, fast_backoff(), connect),
    )
    .await
    .expect("sign-in must become ready once the key set loads");
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(idp.key_requests.load(Ordering::SeqCst), 3);
    assert!(readiness.get().is_some());
}

#[test]
fn only_unreachable_or_unreadable_discovery_is_retried() {
    let transient = |error: ProviderError| matches!(SetupError::from(error), SetupError::Transient(_));
    assert!(transient(
        ProviderMetadata::from_document(&issuer(), b"<html>maintenance</html>", None).unwrap_err()
    ));
    for document in [
        discovery(json!({"issuer": "https://other.example.invalid"})),
        discovery(json!({"code_challenge_methods_supported": ["plain"]})),
        discovery(json!({"token_endpoint": "http://idp.example.invalid/token"})),
    ] {
        assert!(!transient(
            ProviderMetadata::from_document(&issuer(), &document, None).unwrap_err()
        ));
    }
    assert!(!transient(
        ProviderMetadata::from_document(
            &issuer(),
            &discovery(json!({"token_endpoint_auth_methods_supported": ["client_secret_basic"]})),
            Some(ClientAuthentication::Post),
        )
        .unwrap_err()
    ));
}

#[test]
fn backoff_doubles_with_jitter_up_to_its_ceiling() {
    let backoff = Backoff::default();
    for _ in 0..32 {
        let first = backoff.delay(0);
        assert!(
            (Duration::from_millis(500)..=Duration::from_secs(1)).contains(&first),
            "{first:?}"
        );
        let third = backoff.delay(2);
        assert!(
            (Duration::from_secs(2)..=Duration::from_secs(4)).contains(&third),
            "{third:?}"
        );
        let late = backoff.delay(u32::MAX);
        assert!(
            (Duration::from_secs(30)..=Duration::from_secs(60)).contains(&late),
            "{late:?}"
        );
    }
}

fn prepared_config(secret_file: &std::path::Path) -> SignInConfig {
    SignInConfig::from_env(&env(&[
        (PUBLIC_URL, "https://board.example.invalid"),
        (CLIENT_ID, CLIENT),
        (CLIENT_SECRET_FILE, secret_file.to_str().unwrap()),
    ]))
    .unwrap()
    .unwrap()
}

#[tokio::test]
async fn an_unreadable_or_blank_client_secret_still_stops_startup() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    assert!(
        PreparedSignIn::prepare(prepared_config(&missing), ISSUER, TENANT)
            .await
            .is_err()
    );
    let blank = dir.path().join("blank");
    std::fs::write(&blank, "\n").unwrap();
    assert!(
        PreparedSignIn::prepare(prepared_config(&blank), ISSUER, TENANT)
            .await
            .is_err()
    );
    let secret = dir.path().join("secret");
    std::fs::write(&secret, format!("{SECRET}\n")).unwrap();
    assert!(
        PreparedSignIn::prepare(prepared_config(&secret), "http://insecure.example.invalid", TENANT)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_unreachable_idp_neither_stops_startup_nor_makes_sign_in_ready() {
    let nats = Server::start().await;
    let dir = tempfile::tempdir().unwrap();
    let secret = dir.path().join("secret");
    std::fs::write(&secret, format!("{SECRET}\n")).unwrap();
    // Nothing listens on the discard port, so discovery fails the way an IdP outage does.
    let prepared = PreparedSignIn::prepare(prepared_config(&secret), "https://127.0.0.1:9", TENANT)
        .await
        .unwrap();
    let readiness = prepared.readiness();
    assert!(readiness.get().is_none());
    let Err(failure) = prepared.connect(&nats.jetstream().await).await else {
        panic!("sign-in became ready without an IdP");
    };
    assert!(matches!(failure, SetupError::Transient(_)), "{failure:?}");
}

// ---------------------------------------------------------------- without sign-in

async fn serve_without_sign_in(token_entry: TokenEntry) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = BrowserRoutes::WithoutSignIn(token_entry).mount_with_public_authentication(Router::new(), None);
    tokio::spawn(async move { axum::serve(listener, app).await });
    origin
}

#[tokio::test]
async fn without_sign_in_the_session_route_offers_token_entry_only_when_it_is_on() {
    for (token_entry, offered) in [(TokenEntry::Off, false), (TokenEntry::LocalDevelopment, true)] {
        let origin = serve_without_sign_in(token_entry).await;
        let http = reqwest::Client::new();
        let session = http.get(format!("{origin}/auth/session")).send().await.unwrap();
        assert_eq!(session.status(), StatusCode::NOT_FOUND, "{token_entry:?}");
        assert_eq!(session.headers()[header::CACHE_CONTROL], "no-store");
        let body: Value = session.json().await.unwrap();
        assert_eq!(body, json!({"tokenEntry": offered}), "{token_entry:?}");
        for path in [
            "/auth/login",
            WELL_KNOWN_AUTHENTICATION_PATH,
            AUTHENTICATION_CONFIG_PATH,
        ] {
            let response = http.get(format!("{origin}{path}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{token_entry:?} {path}");
        }
    }
}

#[tokio::test]
async fn with_sign_in_the_session_route_never_offers_token_entry() {
    let harness = Harness::start().await;
    let session = harness
        .http
        .get(format!("{}/auth/session", harness.board))
        .send()
        .await
        .unwrap();
    assert_eq!(session.status(), StatusCode::UNAUTHORIZED);
    assert!(!session.text().await.unwrap().contains("tokenEntry"));
}

/// The Console signs people in against the same issuer as Board and forwards their ID token, whose audience is the
/// Console's client. Board must resolve that token to the same caller as its own browser session, so a person keeps
/// one Board identity (issuer, subject and tenant membership) whichever page they use.
#[tokio::test]
async fn a_console_token_and_a_board_session_resolve_to_the_same_board_caller() {
    const CONSOLE_CLIENT: &str = "console-web";
    let harness = Harness::start().await;
    let session = session_id_of(&harness.sign_in().await);
    let identity = harness.sessions.resolve(&session).await.unwrap().unwrap();
    let member = identity.caller_id.clone();
    let graph = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/v1/permissions/check",
            post(move |axum::Json(check): axum::Json<Value>| {
                let granted = check["resource"]["objectId"] == TENANT
                    && check["subject"]["object"]["objectId"] == member.as_str()
                    && check["permission"] != "workload";
                async move {
                    axum::Json(json!({"permissionship": if granted {
                        "PERMISSIONSHIP_HAS_PERMISSION"
                    } else {
                        "PERMISSIONSHIP_NO_PERMISSION"
                    }}))
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });
        origin
    };
    let audiences = crate::auth::accepted_audiences(BEARER_AUDIENCE, Some(CONSOLE_CLIENT)).unwrap();
    let verifier = JwksOidcVerifier::with_static_jwks(issuer(), audiences, harness.idp.keys.jwks.clone());
    let auth = TenantAuthority::with_verifier(Arc::new(verifier), TENANT, &graph, "graph".into())
        .unwrap()
        .with_browser_sign_in(harness.readiness.clone());
    let store = Store::open(harness.js.clone()).await.unwrap();
    let console_token = |subject: &str| {
        mint(
            &harness.idp.keys,
            json!({"sub": subject, "aud": CONSOLE_CLIENT, "azp": CONSOLE_CLIENT, "preferred_username": "ada"}),
        )
    };

    let from_session = auth.session_caller(&store, "", &session, None).await.unwrap();
    let from_console = auth.caller(&store, "", &console_token("person-1"), None).await.unwrap();
    assert_eq!(
        (identity.issuer.as_str(), identity.subject.as_str()),
        (ISSUER, "person-1")
    );
    assert_eq!(from_console.access.principal, from_session.access.principal);
    assert_eq!(from_console.access.role_cap, from_session.access.role_cap);
    let board_domain::board::Principal::Person(id) = &from_session.access.principal else {
        panic!("a signed-in person resolves to a person principal");
    };
    assert_eq!(id.as_str(), identity.caller_id);

    // Another subject from the same issuer is a different caller, and the tenant does not admit it.
    let stranger = auth
        .caller(&store, "", &console_token("person-2"), None)
        .await
        .unwrap_err();
    assert_eq!(stranger.code, ErrorCode::PermissionDenied);
}

mod proxy_tests;
