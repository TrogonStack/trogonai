use super::*;
use crate::Gateway;
use crate::sign_in::constants::{AUDIENCE, AUTH_MODE, ISSUER as ISSUER_SETTING, OIDC, TRUSTED_PROXY};
use axum::Json;
use connectrpc::RequestContext;
use trogon_dashboard_auth::DashboardAuthentication;

const ORIGIN: &str = "https://board.example.com";
const EXTERNAL: [(&str, &str); 4] = [
    (AUTH_MODE, TRUSTED_PROXY),
    (ISSUER_SETTING, ISSUER),
    (AUDIENCE, BEARER_AUDIENCE),
    (PUBLIC_URL, ORIGIN),
];

fn config() -> DashboardAuthentication {
    let BrowserAccess::TrustedProxy(config) = BrowserAccess::from_env(&env(&EXTERNAL)).unwrap() else {
        panic!("external mode required");
    };
    config
}

#[test]
fn explicit_modes_require_complete_unambiguous_configuration() {
    let access = BrowserAccess::deployment(&env(&EXTERNAL), &DashboardFeatures::default()).unwrap();
    assert_eq!(access, BrowserAccess::TrustedProxy(config()));
    assert_eq!(config().spec.public_origin, ORIGIN);
    for missing in [ISSUER_SETTING, AUDIENCE, PUBLIC_URL] {
        let vars: Vec<_> = EXTERNAL.into_iter().filter(|(key, _)| *key != missing).collect();
        assert_eq!(
            BrowserAccess::from_env(&env(&vars)),
            Err(SignInConfigError::MissingProxy(missing.into()))
        );
    }
    for setting in [
        CLIENT_ID,
        CLIENT_SECRET_FILE,
        TOKEN_AUTH_METHOD,
        SESSION_LIFETIME_SECS,
        BROWSER_TOKEN_ENTRY,
    ] {
        let vars = env(&EXTERNAL);
        vars.set(setting, LOCAL_DEVELOPMENT);
        assert_eq!(
            BrowserAccess::from_env(&vars),
            Err(SignInConfigError::MixedProxy(setting))
        );
    }
    for (key, invalid) in [
        (AUTH_MODE, "proxy"),
        (AUTH_MODE, ""),
        (PUBLIC_URL, "https://board.example.com/./"),
        (PUBLIC_URL, "http://board.example.com"),
        (ISSUER_SETTING, "http://issuer.example.com"),
        (AUDIENCE, " "),
    ] {
        let vars = env(&EXTERNAL);
        vars.set(key, invalid);
        assert!(BrowserAccess::from_env(&vars).is_err(), "{key}");
    }
    let direct = env(&[(AUTH_MODE, OIDC)]);
    assert!(BrowserAccess::from_env(&direct).is_err());
    direct.set(PUBLIC_URL, ORIGIN);
    direct.set(CLIENT_ID, CLIENT);
    direct.set(CLIENT_SECRET_FILE, "/run/secrets/board-oidc");
    assert!(matches!(BrowserAccess::from_env(&direct), Ok(BrowserAccess::SignIn(_))));
}

fn authority(keys: &Keys, graph: &str) -> (TenantAuthority, BrowserRoutes) {
    let verifier = JwksOidcVerifier::with_static_jwks(issuer(), vec![BEARER_AUDIENCE.into()], keys.jwks.clone());
    TenantAuthority::with_verifier(Arc::new(verifier), TENANT, graph, "graph".into())
        .unwrap()
        .with_trusted_proxy(&config())
        .unwrap()
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    origin
}

fn token(keys: &Keys) -> String {
    mint(
        keys,
        json!({"sub":"person-1","aud":BEARER_AUDIENCE,"sid":"one","preferred_username":"Person"}),
    )
}

#[tokio::test]
async fn proxy_sessions_verify_signed_bearers_without_board_cookies_or_local_login() {
    let keys = keys();
    let (_, routes) = authority(&keys, "http://127.0.0.1:9");
    let app = Router::new().route("/write", post(async || "written"));
    let board = serve(routes.mount(app, Some(config().public_view()), &features())).await;
    let http = reqwest::Client::new();
    for path in [AUTHENTICATION_CONFIG_PATH, WELL_KNOWN_AUTHENTICATION_PATH] {
        let response = http.get(format!("{board}{path}")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let value = response.json::<Value>().await.unwrap();
        assert_eq!(value["spec"]["methods"][0]["kind"], TRUSTED_PROXY);
        assert_eq!(value["spec"]["session"]["kind"], "external");
        assert_eq!(value, serde_json::to_value(config().public_view()).unwrap());
    }
    for path in ["/auth/login", "/auth/callback", "/auth/logout"] {
        let response = http.get(format!("{board}{path}")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    let session = || http.get(format!("{board}/auth/session"));
    let jwt = token(&keys);
    let capabilities = || http.get(format!("{board}{CAPABILITIES_PATH}"));
    for request in [
        capabilities(),
        capabilities().bearer_auth("not-a-token"),
        capabilities().header("x-forwarded-user", "person-1"),
    ] {
        let denied = request.send().await.unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(denied.headers()[header::CACHE_CONTROL], "no-store");
    }
    let enabled = capabilities().bearer_auth(&jwt).send().await.unwrap();
    assert_eq!(enabled.status(), StatusCode::OK);
    assert_eq!(enabled.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(enabled.json::<Value>().await.unwrap(), board_capabilities());
    let response = session().bearer_auth(&jwt).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(body["subject"], "person-1");
    assert_eq!(body["issuer"], ISSUER);
    assert_eq!(body["displayName"], "Person");
    assert_eq!(body["external"], true);
    assert!(body["expiresAtMs"].as_u64().unwrap() > now() * 1000);
    assert!(!body["sessionTag"].as_str().unwrap().is_empty());
    assert!(!body.to_string().contains(&jwt));
    let claims = json!({"sub":"person-1","aud":BEARER_AUDIENCE});
    for request in [
        session(),
        session().header(
            header::COOKIE,
            format!("{SESSION_COOKIE}={}", SessionId::generate().unwrap().expose()),
        ),
        session().header("x-forwarded-user", "person-1"),
        session().bearer_auth("handle"),
        session().bearer_auth(&jwt).bearer_auth(&jwt),
        session().bearer_auth(mint_without(&keys, claims.clone(), &["aud"])),
        session().bearer_auth(mint_without(&keys, claims, &["iss"])),
        session().bearer_auth(mint(&keys, json!({"sub":"person-1","aud":CLIENT}))),
        session().bearer_auth(mint(
            &keys,
            json!({"sub":"person-1","aud":BEARER_AUDIENCE,"iss":"https://wrong.example.com"}),
        )),
        session().bearer_auth(mint(
            &keys,
            json!({"sub":"person-1","aud":BEARER_AUDIENCE,"exp":now()-1}),
        )),
    ] {
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.json::<Value>().await.unwrap(), json!({"external": true}));
    }
    let write = || http.post(format!("{board}/write")).bearer_auth(&jwt);
    for request in [
        write(),
        write().header(header::ORIGIN, "https://other.example.com"),
        write().header(header::ORIGIN, ORIGIN).header(header::ORIGIN, ORIGIN),
    ] {
        assert_eq!(request.send().await.unwrap().status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(
        write().header(header::ORIGIN, ORIGIN).send().await.unwrap().status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn proxy_api_rechecks_tenant_membership_and_refuses_stale_sessions_and_handle_minting() {
    let keys = keys();
    let jwt = token(&keys);
    let verifier = JwksOidcVerifier::with_static_jwks(issuer(), vec![BEARER_AUDIENCE.into()], keys.jwks.clone());
    let verified = verifier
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
    let (auth, routes) = authority(&keys, &graph);
    let nats = Server::start().await;
    let gateway = Gateway {
        store: Store::open(nats.jetstream().await)
            .await
            .unwrap()
            .with_tenant_id(TENANT),
        auth: Arc::new(auth),
    };
    let router = gateway
        .router_with_vercel_reads(
            &format!("brd_{}", ulid::Ulid::generate().to_string().to_ascii_lowercase()),
            format!("{ORIGIN}/compat/vercel").parse().unwrap(),
            BEARER_AUDIENCE,
        )
        .unwrap();
    let (_, disabled) = authority(&keys, &graph);
    let offline = serve(disabled.mount(
        router.clone(),
        Some(config().public_view()),
        &DashboardFeatures::default(),
    ))
    .await;
    let board = serve(routes.mount(router, Some(config().public_view()), &features())).await;
    let http = reqwest::Client::new();
    let session = http
        .get(format!("{board}/auth/session"))
        .bearer_auth(&jwt)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let tag = session["sessionTag"].as_str().unwrap();
    for path in [
        "/board",
        "/auth/session",
        WELL_KNOWN_AUTHENTICATION_PATH,
        CAPABILITIES_PATH,
    ] {
        let result = http
            .get(format!("{offline}{path}"))
            .bearer_auth(&jwt)
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let list_disabled = || http.get(format!("{offline}/v1alpha1/boards"));
    assert_eq!(list_disabled().send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        list_disabled().bearer_auth(&jwt).send().await.unwrap().status(),
        StatusCode::OK
    );
    let cross_origin = http
        .post(format!("{offline}/v1alpha1/boards"))
        .bearer_auth(&jwt)
        .header(header::ORIGIN, "https://other.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);
    let boards = || http.get(format!("{board}/v1alpha1/boards"));
    let list = || boards().bearer_auth(&jwt).header("Board-Session", tag);
    assert_eq!(
        http.get(format!("{board}/board")).send().await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(list().send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(
        boards().bearer_auth(&jwt).send().await.unwrap().status(),
        StatusCode::OK
    );
    let other = mint(&keys, json!({"sub":"person-1","aud":BEARER_AUDIENCE,"sid":"two"}));
    for request in [
        boards().bearer_auth(other).header("Board-Session", tag),
        list().header("Board-Session", tag),
    ] {
        assert_eq!(request.send().await.unwrap().status(), StatusCode::CONFLICT);
    }
    for request in [boards(), boards().bearer_auth("not-a-token"), list().bearer_auth(&jwt)] {
        assert_eq!(request.send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }
    for path in ["inbox/connector/next", "watchers/matches"] {
        let response = http
            .get(format!("{board}/compat/vercel/{path}"))
            .bearer_auth(&jwt)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let changed = http
        .get(format!("{board}/compat/vercel/me"))
        .bearer_auth(&jwt)
        .header("Board-Session", "stale")
        .send()
        .await
        .unwrap();
    assert_eq!(changed.status(), StatusCode::CONFLICT);
    let upload = http
        .put(format!("{board}/compat/vercel/attachment-payloads/ticket"))
        .header(header::ORIGIN, ORIGIN)
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::UNAUTHORIZED);
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, format!("Bearer {jwt}").parse().unwrap());
    let ctx = RequestContext::new(headers);
    let caller = gateway.caller(&ctx, "").await.unwrap();
    assert_eq!(
        caller.credential_until,
        Some(session["expiresAtMs"].as_u64().unwrap() / 1000)
    );
    let denied = gateway
        .narrow_handle_credential(&ctx, "", "test", Default::default(), 30)
        .await
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::PermissionDenied);
    allowed.store(false, Ordering::SeqCst);
    assert_eq!(list().send().await.unwrap().status(), StatusCode::FORBIDDEN);
}
