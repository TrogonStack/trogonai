use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};

use a2a_auth_callout::{
    AudienceAccount,
    credentials::oidc::{BearerToken, JwksOidcVerifier, OidcIssuerUrl, OidcVerifier},
};
use axum::{Json, Router, routing::post};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_runtime::{Store, test_support::Server};
use connectrpc::{ErrorCode, RequestContext};
use http::{HeaderMap, StatusCode, header};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, jwk::JwkSet};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, rand_core::OsRng, traits::PublicKeyParts};
use serde_json::{Value, json};
use trogon_dashboard_auth::DashboardAuthentication;
use trogon_std::env::InMemoryEnv;

use super::{
    AuthMode, AuthModeError,
    constants::{AUDIENCE, AUTH_MODE, ISSUER as ISSUER_SETTING, PUBLIC_URL, TRUSTED_PROXY},
};
use crate::{
    Gateway,
    auth::{Authority, TenantAuthority},
};

const ISSUER: &str = "https://issuer.example.invalid";
const TENANT: &str = "board-test";
const BEARER_AUDIENCE: &str = "board";
const PUBLIC_ORIGIN: &str = "https://board.example.com";
const SETTINGS: [(&str, &str); 4] = [
    (AUTH_MODE, TRUSTED_PROXY),
    (ISSUER_SETTING, ISSUER),
    (AUDIENCE, BEARER_AUDIENCE),
    (PUBLIC_URL, PUBLIC_ORIGIN),
];

fn env(vars: &[(&str, &str)]) -> InMemoryEnv {
    let env = InMemoryEnv::new();
    for (key, value) in vars {
        env.set(*key, *value);
    }
    env
}

fn mode() -> AuthMode {
    AuthMode::from_env(&env(&SETTINGS)).unwrap()
}

fn config() -> DashboardAuthentication {
    let AuthMode::TrustedProxy(config) = mode() else {
        panic!("trusted-proxy mode required");
    };
    config
}

#[test]
fn an_unset_mode_is_bearer_only() {
    for vars in [&[][..], &[(PUBLIC_URL, PUBLIC_ORIGIN)]] {
        assert_eq!(AuthMode::from_env(&env(vars)), Ok(AuthMode::Bearer));
    }
}

#[test]
fn trusted_proxy_mode_requires_complete_valid_settings() {
    assert_eq!(config().spec.public_origin, PUBLIC_ORIGIN);
    for missing in [ISSUER_SETTING, AUDIENCE, PUBLIC_URL] {
        let vars: Vec<_> = SETTINGS.into_iter().filter(|(key, _)| *key != missing).collect();
        assert_eq!(AuthMode::from_env(&env(&vars)), Err(AuthModeError::Missing(missing)));
    }
    for invalid in ["proxy", "oidc", ""] {
        let vars = env(&SETTINGS);
        vars.set(AUTH_MODE, invalid);
        assert_eq!(AuthMode::from_env(&vars), Err(AuthModeError::AuthMode), "{invalid}");
    }
    for (key, invalid) in [
        (PUBLIC_URL, "https://board.example.com/./"),
        (PUBLIC_URL, "https://board.example.com/board"),
        (PUBLIC_URL, "https://user:pass@board.example.com"),
        (PUBLIC_URL, "http://board.example.com"),
        (PUBLIC_URL, "board.example.com"),
        (ISSUER_SETTING, "http://issuer.example.com"),
        (AUDIENCE, " "),
    ] {
        let vars = env(&SETTINGS);
        vars.set(key, invalid);
        assert!(
            matches!(AuthMode::from_env(&vars), Err(AuthModeError::Contract(_))),
            "{key}={invalid}"
        );
    }
}

struct Keys {
    encoding: EncodingKey,
    jwks: JwkSet,
}

fn keys() -> Keys {
    let private = RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
    let public = private.to_public_key();
    let jwks = serde_json::from_value(json!({"keys":[{
        "kty":"RSA","alg":"RS256","kid":"ingress","use":"sig","key_ops":["verify"],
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
    header.kid = Some("ingress".into());
    let mut claims = claims.as_object().unwrap().clone();
    claims.entry("iss").or_insert(json!(ISSUER));
    claims.entry("iat").or_insert(json!(now()));
    claims.entry("exp").or_insert(json!(now() + 300));
    for name in omitted {
        claims.remove(*name);
    }
    encode(&header, &claims, &keys.encoding).unwrap()
}

fn token(keys: &Keys) -> String {
    mint(
        keys,
        json!({"sub":"person-1","aud":BEARER_AUDIENCE,"sid":"one","preferred_username":"Person"}),
    )
}

fn verifier(keys: &Keys) -> JwksOidcVerifier {
    JwksOidcVerifier::with_static_jwks(
        OidcIssuerUrl::parse(ISSUER).unwrap(),
        vec![BEARER_AUDIENCE.into()],
        keys.jwks.clone(),
    )
}

fn authority(keys: &Keys, graph: &str) -> TenantAuthority {
    TenantAuthority::with_verifier(Arc::new(verifier(keys)), TENANT, graph, "graph".into())
        .unwrap()
        .with_trusted_proxy(&config())
        .unwrap()
}

fn bearer(token: &str) -> HeaderMap {
    HeaderMap::from_iter([(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())])
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    origin
}

#[tokio::test]
async fn only_a_write_from_the_public_origin_passes_the_guard() {
    let app = || Router::new().route("/write", post(async || "written").get(async || "read"));
    let guarded = serve(mode().guard(app())).await;
    let bearer_only = serve(AuthMode::Bearer.guard(app())).await;
    let http = reqwest::Client::new();
    let write = |board: &str| http.post(format!("{board}/write")).bearer_auth("ingress");
    for request in [
        write(&guarded),
        write(&guarded).header(header::ORIGIN, "https://other.example.com"),
        write(&guarded)
            .header(header::ORIGIN, PUBLIC_ORIGIN)
            .header(header::ORIGIN, PUBLIC_ORIGIN),
    ] {
        assert_eq!(request.send().await.unwrap().status(), StatusCode::FORBIDDEN);
    }
    for request in [
        write(&guarded).header(header::ORIGIN, PUBLIC_ORIGIN),
        http.get(format!("{guarded}/write")),
        write(&bearer_only),
    ] {
        assert_eq!(request.send().await.unwrap().status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn proxy_api_rechecks_tenant_membership_and_refuses_stale_sessions_and_handle_minting() {
    let keys = keys();
    let jwt = token(&keys);
    let verified = verifier(&keys)
        .verify(
            &BearerToken::new(jwt.as_str()),
            &AudienceAccount::try_new(TENANT).unwrap(),
        )
        .await
        .unwrap();
    let member = verified.claims().caller_id.as_str().to_owned();
    let allowed = Arc::new(AtomicBool::new(true));
    let graph = serve(Router::new().route("/v1/permissions/check", post({
        let allowed = allowed.clone();
        move |Json(check): Json<Value>| {
            let granted = allowed.load(Ordering::SeqCst)
                && check["resource"]["objectId"] == TENANT
                && check["subject"]["object"]["objectId"] == member.as_str()
                && check["permission"] != "workload";
            async move {
                Json(json!({"permissionship": if granted { "PERMISSIONSHIP_HAS_PERMISSION" } else { "PERMISSIONSHIP_NO_PERMISSION" }}))
            }
        }
    }))).await;
    let auth = authority(&keys, &graph);
    let session = auth
        .trusted_proxy()
        .unwrap()
        .authenticate(&bearer(&jwt))
        .await
        .unwrap()
        .session()
        .clone();
    let tag = session.session_tag.as_str();
    let nats = Server::start_dedicated().await;
    let gateway = Gateway {
        store: Store::open(nats.jetstream().await).await.unwrap().with_parent(TENANT),
        auth: Arc::new(auth),
    };
    let router = gateway
        .router_with_vercel_reads(
            &format!("brd_{}", ulid::Ulid::generate().to_string().to_ascii_lowercase()),
            format!("{PUBLIC_ORIGIN}/compat/vercel").parse().unwrap(),
            BEARER_AUDIENCE,
        )
        .unwrap();
    let board = serve(mode().guard(router)).await;
    let client = nats.jetstream().await.client();
    let _service = gateway.micro(&client).await.unwrap();
    for (tags, expected) in [
        (vec![tag], None),
        (vec!["stale"], Some("10")),
        (vec![tag, tag], Some("10")),
    ] {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert("Authorization", format!("Bearer {jwt}").as_str());
        headers.insert("Content-Type", grpc_nats_micro::ContentType::Protobuf.header_value());
        for value in tags {
            headers.append("Board-Session", value);
        }
        let reply = client
            .request_with_headers("trogonai.board.v1alpha1.ListBoards", headers, bytes::Bytes::new())
            .await
            .unwrap();
        let headers = reply.headers.unwrap();
        assert_eq!(headers.get("Nats-Service-Error-Code").map(|v| v.as_str()), expected);
    }
    let http = reqwest::Client::new();
    let get = |path: &str| http.get(format!("{board}{path}"));
    // The Console owns every page and its sign-in; Board answers only its API.
    for path in [
        "/board",
        "/board.js",
        "/board/inspect",
        "/auth/login",
        "/auth/session",
        "/auth/config",
        "/.well-known/trogonai-authentication",
        "/api/capabilities",
    ] {
        let response = get(path).bearer_auth(&jwt).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let boards = || get("/v1alpha1/boards");
    let list = || boards().bearer_auth(&jwt).header("Board-Session", tag);
    for request in [list(), boards().bearer_auth(&jwt)] {
        assert_eq!(request.send().await.unwrap().status(), StatusCode::OK);
    }
    let other = mint(&keys, json!({"sub":"person-1","aud":BEARER_AUDIENCE,"sid":"two"}));
    for request in [
        boards().bearer_auth(other).header("Board-Session", tag),
        list().header("Board-Session", tag),
    ] {
        assert_eq!(request.send().await.unwrap().status(), StatusCode::CONFLICT);
    }
    let claims = json!({"sub":"person-1","aud":BEARER_AUDIENCE});
    for request in [
        boards(),
        boards().header(header::COOKIE, "__Host-board_session=browser-session"),
        boards().header("x-forwarded-user", "person-1"),
        boards().bearer_auth("not-a-token"),
        list().bearer_auth(&jwt),
        boards().bearer_auth(mint_without(&keys, claims.clone(), &["aud"])),
        boards().bearer_auth(mint_without(&keys, claims, &["iss"])),
        boards().bearer_auth(mint(&keys, json!({"sub":"person-1","aud":"board-web"}))),
        boards().bearer_auth(mint(
            &keys,
            json!({"sub":"person-1","aud":BEARER_AUDIENCE,"iss":"https://wrong.example.com"}),
        )),
        boards().bearer_auth(mint(
            &keys,
            json!({"sub":"person-1","aud":BEARER_AUDIENCE,"exp":now()-1}),
        )),
    ] {
        assert_eq!(request.send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }
    let cross_origin = http
        .post(format!("{board}/v1alpha1/boards"))
        .bearer_auth(&jwt)
        .header(header::ORIGIN, "https://other.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);
    for path in ["inbox/connector/next", "watchers/matches"] {
        let response = get(&format!("/compat/vercel/{path}"))
            .bearer_auth(&jwt)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let changed = get("/compat/vercel/me")
        .bearer_auth(&jwt)
        .header("Board-Session", "stale")
        .send()
        .await
        .unwrap();
    assert_eq!(changed.status(), StatusCode::CONFLICT);
    let upload = http
        .put(format!("{board}/compat/vercel/attachment-payloads/ticket"))
        .header(header::ORIGIN, PUBLIC_ORIGIN)
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::UNAUTHORIZED);
    let ctx = RequestContext::new(bearer(&jwt));
    let caller = gateway.caller(&ctx, "").await.unwrap();
    assert_eq!(caller.credential_until, Some(session.expires_at_ms / 1000));
    let denied = gateway
        .narrow_handle_credential(&ctx, "", "test", Default::default(), 30)
        .await
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::PermissionDenied);
    allowed.store(false, Ordering::SeqCst);
    assert_eq!(list().send().await.unwrap().status(), StatusCode::FORBIDDEN);
}
