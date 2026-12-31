//! One relay with browser sign-in and API tokens. The cookie and the token always name different people.
use super::*;
use crate::console::authentication::{ApiTokens, bearer_contract};
use a2a_auth_callout::credentials::oidc::JwksOidcVerifier;
use trogon_dashboard_auth::proxy::TrustedProxy;
use trogon_oidc::{AuthConfig, JwtConfig};

const API: &str = "console-api";
const BROWSER_PERSON: &str = "person.example";
const TOKEN_PERSON: &str = "other.example";
const SESSION_ROUTES: [&str; 4] = [
    "/auth/login",
    "/auth/logout",
    "/auth/session",
    "/internal/board-credential",
];

/// The API tokens a relay at `console` accepts beside its browser sign-in.
pub(super) fn api_tokens(
    issuer: &str,
    keys: Value,
    tenant: &TenantAccount,
    console: &str,
    audience: &str,
) -> ApiTokens {
    let methods = AuthConfig::from(direct_oidc_config(issuer, CLIENT, console).unwrap())
        .with_bearer(JwtConfig::try_new(issuer, [audience]).unwrap())
        .unwrap();
    let verifier = JwksOidcVerifier::with_static_jwks(
        OidcIssuerUrl::parse(issuer).unwrap(),
        vec![audience.to_owned()],
        serde_json::from_value(keys).unwrap(),
    );
    let contract = bearer_contract(&methods, console).unwrap();
    let verifier = TrustedProxy::with_verifier(&contract, tenant.as_str(), Arc::new(verifier)).unwrap();
    ApiTokens::new(methods, verifier)
}

fn api_app(f: &BrowserFixture) -> Router {
    let tokens = api_tokens(&f.issuer.issuer, signing_keys(&f.issuer), &f.tenant, CONSOLE, API);
    router(
        Console {
            origin: public_origin(CONSOLE).unwrap(),
            oauth: None,
            sessions: f.sessions.clone(),
        },
        Some(tokens),
        Relay {
            tenant: f.tenant.clone(),
            nats: f.relay_nats.clone(),
        },
    )
}

fn api_claims(issuer: &Issuer) -> Value {
    let mut body = claims(&issuer.issuer, UNIX_EPOCH.elapsed().unwrap().as_secs());
    body["aud"] = json!(API);
    body["sub"] = json!(TOKEN_PERSON);
    body.as_object_mut().unwrap().remove("nonce");
    body
}

fn with_authorization(mut request: Request<Body>, value: &str) -> Request<Body> {
    request
        .headers_mut()
        .append(header::AUTHORIZATION, value.parse().unwrap());
    request
}

fn authorized(request: Request<Body>, token: &str) -> Request<Body> {
    with_authorization(request, &format!("Bearer {token}"))
}

fn without(mut request: Request<Body>, name: header::HeaderName) -> Request<Body> {
    request.headers_mut().remove(name);
    request
}

/// What an API client sends: no cookie and no `Origin`.
fn api_request(request: Request<Body>, token: &str) -> Request<Body> {
    authorized(without(without(request, header::COOKIE), header::ORIGIN), token)
}

fn person(issuer: &Issuer, tenant: &TenantAccount, subject: &str) -> SubjectPrincipal {
    TenantMembership::for_oidc_subject(
        a2a_auth_callout::TenantAccount::parse(tenant.as_str()).unwrap(),
        &OidcIssuerUrl::parse(&issuer.issuer).unwrap(),
        &ExternalSubject::new(subject).unwrap(),
    )
    .unwrap()
    .principal()
    .clone()
}

#[tokio::test]
async fn one_relay_serves_browser_sessions_and_api_tokens_as_exactly_one_person() {
    let f = browser_fixture().await;
    let app = api_app(&f);
    let active = login(&app, &f.issuer, "other=1", BROWSER_PERSON).await;
    let token = sign(&f.issuer, &api_claims(&f.issuer));
    inventory(&f.client).await;
    let access = tempfile::NamedTempFile::new().unwrap();
    let grant = |subject, project| {
        format!(
            "[[readers]]\ntenant = '{}'\nperson = '{}'\nproject = '{project}'\n",
            f.tenant,
            person(&f.issuer, &f.tenant, subject).id()
        )
    };
    std::fs::write(
        access.path(),
        grant(BROWSER_PERSON, "browser-project") + &grant(TOKEN_PERSON, "token-project"),
    )
    .unwrap();
    let service = credential_directory::serve(&f.client, access.path().to_owned())
        .await
        .unwrap();

    send(&app, query(&active, "browser-project"), StatusCode::OK).await;
    send(&app, query(&active, "token-project"), StatusCode::FORBIDDEN).await;
    let cookie_only = without(query(&active, "browser-project"), header::ORIGIN);
    send(&app, cookie_only, StatusCode::FORBIDDEN).await;

    let api = |project| api_request(query("", project), &token);
    send(&app, api("token-project"), StatusCode::OK).await;
    send(&app, api("browser-project"), StatusCode::FORBIDDEN).await;
    for path in ["/auth/provider/status", "/auth/provider/test"] {
        // This relay has no provider policy, so an admitted caller finds nothing.
        send(&app, api_request(post(path, ""), &token), StatusCode::NOT_FOUND).await;
        let unmarked = without(post(path, &active), header::ORIGIN);
        send(&app, unmarked, StatusCode::FORBIDDEN).await;
    }

    let both = |project| authorized(query(&active, project), &token);
    send(&app, both("token-project"), StatusCode::OK).await;
    send(&app, both("browser-project"), StatusCode::FORBIDDEN).await;
    let mut foreign = both("token-project");
    foreign
        .headers_mut()
        .insert(header::ORIGIN, "https://other.example".parse().unwrap());
    send(&app, foreign, StatusCode::FORBIDDEN).await;
    // Only a page names a session, and no page session belongs to a token.
    let mut paged = both("token-project");
    paged.headers_mut().insert("trogonai-session", "page".parse().unwrap());
    send(&app, paged, StatusCode::CONFLICT).await;
    service.stop().await.unwrap();
}

#[tokio::test]
async fn an_unusable_authorization_header_never_falls_back_to_the_cookie_session() {
    let f = browser_fixture().await;
    let app = api_app(&f);
    let active = login(&app, &f.issuer, "other=1", BROWSER_PERSON).await;
    let signed = |field: &str, value: Value| {
        let mut body = api_claims(&f.issuer);
        body[field] = value;
        format!("Bearer {}", sign(&f.issuer, &body))
    };
    let valid = format!("Bearer {}", sign(&f.issuer, &api_claims(&f.issuer)));
    let (id_token, _, _) = signed_login(&f.issuer, "browser-nonce", TOKEN_PERSON);
    for unusable in [
        String::new(),
        "Bearer".into(),
        "Basic dXNlcjpwYXNz".into(),
        "Bearer not-a-jwt".into(),
        format!("{valid}x"),
        format!("Bearer {id_token}"),
        signed("aud", json!("another-api")),
        signed("iss", json!("https://other.example")),
        signed("exp", json!(1)),
    ] {
        for request in [
            query(&active, "project-a"),
            without(query(&active, "project-a"), header::ORIGIN),
            post("/auth/provider/status", &active),
            post("/auth/provider/test", &active),
        ] {
            let reply = send(&app, with_authorization(request, &unusable), StatusCode::UNAUTHORIZED).await;
            assert!(!reply.headers().contains_key(header::SET_COOKIE));
        }
    }
    let repeated = with_authorization(with_authorization(query(&active, "project-a"), &valid), &valid);
    send(&app, repeated, StatusCode::UNAUTHORIZED).await;
}

#[tokio::test]
async fn an_authorization_header_never_reaches_the_cookie_owners_session_or_board_credential() {
    let f = browser_fixture().await;
    let app = api_app(&f);
    let active = login(&app, &f.issuer, "other=1", BROWSER_PERSON).await;
    let token = sign(&f.issuer, &api_claims(&f.issuer));
    for path in SESSION_ROUTES {
        for value in [&format!("Bearer {token}"), "Bearer unusable"] {
            let reply = send(
                &app,
                with_authorization(post(path, &active), value),
                StatusCode::UNAUTHORIZED,
            )
            .await;
            assert!(!reply.headers().contains_key(header::SET_COOKIE));
        }
    }
    let callback = Request::get("/auth/callback?code=code&state=state")
        .header(header::COOKIE, &active)
        .body(Body::empty())
        .unwrap();
    send(&app, authorized(callback, &token), StatusCode::UNAUTHORIZED).await;

    send(&app, post("/auth/session", &active), StatusCode::NO_CONTENT).await;
    send(&app, post("/internal/board-credential", &active), StatusCode::OK).await;
}

#[tokio::test]
async fn authorization_is_ignored_while_api_tokens_are_off() {
    let f = browser_fixture().await;
    let active = login(&f.app, &f.issuer, "other=1", BROWSER_PERSON).await;
    let token = sign(&f.issuer, &api_claims(&f.issuer));
    for value in [&format!("Bearer {token}"), "Bearer unusable"] {
        let request = |path, cookie| with_authorization(post(path, cookie), value);
        send(&f.app, request("/auth/session", &active), StatusCode::NO_CONTENT).await;
        send(&f.app, request("/internal/board-credential", &active), StatusCode::OK).await;
        send(&f.app, request("/auth/provider/status", &active), StatusCode::NOT_FOUND).await;
        send(&f.app, request("/auth/provider/status", ""), StatusCode::UNAUTHORIZED).await;
        let unmarked = without(request("/auth/provider/status", &active), header::ORIGIN);
        send(&f.app, unmarked, StatusCode::FORBIDDEN).await;
    }
}

#[tokio::test]
async fn an_api_token_that_expires_in_flight_cannot_receive_the_reply() {
    let f = browser_fixture().await;
    let app = api_app(&f);
    let active = login(&app, &f.issuer, "other=1", BROWSER_PERSON).await;
    let mut requests = f.client.subscribe(f.subject.clone()).await.unwrap();
    f.client.flush().await.unwrap();
    let mut claims = api_claims(&f.issuer);
    let expiry = UNIX_EPOCH.elapsed().unwrap().as_secs() + 3;
    claims["exp"] = json!(expiry);
    let request = authorized(query(&active, "project-a"), &sign(&f.issuer, &claims));
    tokio::join!(send(&app, request, StatusCode::UNAUTHORIZED), async {
        let request = tokio::time::timeout(Duration::from_secs(5), requests.next())
            .await
            .unwrap()
            .unwrap();
        let remaining = Duration::from_secs(expiry).saturating_sub(UNIX_EPOCH.elapsed().unwrap());
        tokio::time::sleep(remaining).await;
        let late = ListEligibleCredentialsResponse {
            credential_options: vec![],
            secret_refs: vec!["A".repeat(43)],
        };
        f.client
            .publish(request.reply.unwrap(), late.encode_to_vec().into())
            .await
            .unwrap();
    });
}
