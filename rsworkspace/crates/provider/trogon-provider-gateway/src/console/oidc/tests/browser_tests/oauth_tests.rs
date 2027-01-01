use super::*;

fn provider_post(path: &str, cookie: &str) -> Request<Body> {
    let mut request = post(path, cookie);
    if path != "/auth/provider/status" {
        request.headers_mut().insert(
            header::CONTENT_TYPE,
            "application/x-www-form-urlencoded".parse().unwrap(),
        );
    }
    if matches!(path, "/auth/provider/reconnect" | "/auth/provider/disconnect") {
        *request.body_mut() = Body::from("connectionId=personal-connection&revision=9007199254740993");
    }
    request
}

async fn check_callback(app: &Router, cookie: &str) {
    let request = Request::get("/auth/provider/callback?error=access_denied&state=unbound")
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let reply = send(app, request, StatusCode::BAD_REQUEST).await;
    assert!(!reply.headers().contains_key(header::LOCATION));
    assert!(!reply.headers().contains_key(header::SET_COOKIE));
    assert!(to_bytes(reply.into_body(), 1024).await.unwrap().is_empty());
}

#[tokio::test]
async fn personal_oauth_checks_origin_and_login_before_disclosing_availability() {
    let fixture = browser_fixture().await;
    let app = &fixture.app;
    let active = login(app, &fixture.issuer, "other=1", "person.example").await;
    let paths = [
        "/auth/provider/status",
        "/auth/provider/test",
        "/auth/provider/connect",
        "/auth/provider/reconnect",
        "/auth/provider/disconnect",
    ];
    for path in paths {
        let mut missing = provider_post(path, &active);
        missing.headers_mut().remove(header::ORIGIN);
        send(app, missing, StatusCode::FORBIDDEN).await;
        let mut foreign = provider_post(path, &active);
        foreign
            .headers_mut()
            .insert(header::ORIGIN, "https://other.example".parse().unwrap());
        send(app, foreign, StatusCode::FORBIDDEN).await;
        send(app, provider_post(path, &active), StatusCode::NOT_FOUND).await;
    }
    check_callback(app, &active).await;
    send(app, post("/auth/logout", &active), StatusCode::NO_CONTENT).await;
    for path in paths {
        send(app, provider_post(path, &active), StatusCode::UNAUTHORIZED).await;
    }
    check_callback(app, "other=1").await;
}

enum CallbackMode {
    Automatic,
    Manual,
}

impl CallbackMode {
    fn account_post(&self, path: &str, cookie: &str) -> Request<Body> {
        let mut request = provider_post(path, cookie);
        if matches!(self, Self::Manual) {
            request.headers_mut().insert(
                header::CONTENT_TYPE,
                "application/x-www-form-urlencoded".parse().unwrap(),
            );
            *request.body_mut() = Body::from("slot=work");
        }
        request
    }

    async fn check_profiles(&self, app: &Router, cookie: &str) {
        let status = self.account_post("/auth/provider/status", cookie);
        let reply = send(app, status, StatusCode::OK).await;
        let body = to_bytes(reply.into_body(), 4096).await.unwrap();
        let view: Value = serde_json::from_slice(&body).unwrap();
        assert!(view.get("authorizationOrigin").is_none());
        let slots = view["accounts"].as_array().unwrap();
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0]["slot"], "default");
        assert_eq!(slots[1]["slot"], "work");
        let selected = match self {
            Self::Automatic => &slots[0],
            Self::Manual => &slots[1],
        };
        assert_eq!(view["slot"], selected["slot"]);
        assert_eq!(view["label"], selected["label"]);
        assert_eq!(view["project"], "project");
        assert_eq!(view["state"], "available");
        assert!(view.get("connectionId").is_none() && view.get("revision").is_none());
    }

    fn request(&self, cookies: &str, state: &str) -> Request<Body> {
        let path = "/auth/provider/callback";
        let query = match self {
            Self::Automatic => format!("state={state}&error=access_denied"),
            Self::Manual => format!("state={state}&code=fixture%2Bcode%3D"),
        };
        match self {
            Self::Automatic => Request::get(format!("{path}?{query}"))
                .header(header::COOKIE, cookies)
                .body(Body::empty())
                .unwrap(),
            Self::Manual => {
                let mut request = post(path, cookies);
                request
                    .headers_mut()
                    .insert(header::CONTENT_TYPE, "text/plain;charset=UTF-8".parse().unwrap());
                *request.body_mut() = Body::from(format!("{CONSOLE}{path}?{query}"));
                request
            }
        }
    }
}

async fn check_rejected_pastes(app: &Router, cookies: &str) {
    let paste = || CallbackMode::Manual.request(cookies, "bound");
    let mut missing = paste();
    missing.headers_mut().remove(header::ORIGIN);
    let mut foreign = paste();
    foreign
        .headers_mut()
        .insert(header::ORIGIN, "https://other.example".parse().unwrap());
    let mut extra = paste();
    extra.headers_mut().append(header::ORIGIN, CONSOLE.parse().unwrap());
    let mut query = paste();
    *query.uri_mut() = "/auth/provider/callback?state=other".parse().unwrap();
    let mut wrong = paste();
    *wrong.body_mut() = Body::from("https://other.example/auth/provider/callback?state=bound&error=access_denied");
    let mut oversized = paste();
    *oversized.body_mut() = Body::from("a".repeat(16 * 1024 + 1));
    let mut media = paste();
    media
        .headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    for request in [missing, foreign, extra, query, wrong, oversized, media] {
        let reply = send(app, request, StatusCode::BAD_REQUEST).await;
        assert!(!reply.headers().contains_key(header::LOCATION));
        assert!(!reply.headers().contains_key(header::SET_COOKIE));
        assert!(to_bytes(reply.into_body(), 1024).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn signed_in_person_starts_consent_and_only_connector_cookie_reaches_callback_service() {
    check_handoff(CallbackMode::Automatic).await;
}

#[tokio::test]
async fn manual_callback_requires_origin_and_both_cookies_before_the_same_handoff() {
    check_handoff(CallbackMode::Manual).await;
}

async fn check_handoff(flow: CallbackMode) {
    let tenant = tenant();
    let issuer = Issuer::new().await;
    let sessions = issuer.discover(issuer.metadata(), &tenant).await.unwrap();
    let (server, oauth, mut callbacks) = crate::console::oauth::tests::fixture(&tenant).await;
    let app = router(
        Console {
            origin: public_origin(CONSOLE).unwrap(),
            sessions: sessions.clone(),
            oauth: Some(oauth),
        },
        None,
        Relay {
            tenant: tenant.clone(),
            nats: NatsConfig::from_url(server.address()).with_tls(NatsTls::Disabled),
        },
    );
    let login_cookie = login(&app, &issuer, "other=1", "person.example").await;
    flow.check_profiles(&app, &login_cookie).await;
    for (accept, expose) in [
        (&["application/json"][..], true),
        (&["*/*"][..], false),
        (&["application/json", "application/json"][..], false),
        (&["application/json, text/html"][..], false),
    ] {
        let mut status = flow.account_post("/auth/provider/status", &login_cookie);
        for value in accept {
            status.headers_mut().append(header::ACCEPT, value.parse().unwrap());
        }
        let reply = send(&app, status, StatusCode::OK).await;
        assert!(!reply.headers().contains_key(header::LOCATION));
        let body = to_bytes(reply.into_body(), 4096).await.unwrap();
        let view: Value = serde_json::from_slice(&body).unwrap();
        if expose {
            assert_eq!(view["authorizationOrigin"], "https://identity.example.org");
        } else {
            assert!(view.get("authorizationOrigin").is_none());
        }
        assert!(view.get("authorizationUrl").is_none());
    }
    let reply = send(
        &app,
        flow.account_post("/auth/provider/connect", &login_cookie),
        StatusCode::SEE_OTHER,
    )
    .await;
    assert!(
        reply.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .starts_with("https://identity.example.org/authorize?")
    );
    let provider_cookie = cookie(&reply);
    let both = format!("other=1; {login_cookie}; {provider_cookie}");
    if matches!(flow, CallbackMode::Manual) {
        check_rejected_pastes(&app, &both).await;
    }
    send(&app, flow.request(&login_cookie, "bound"), StatusCode::BAD_REQUEST).await;
    send(&app, flow.request(provider_cookie, "bound"), StatusCode::BAD_REQUEST).await;
    assert!(callbacks.try_recv().is_err());
    send(&app, flow.request(&both, "unknown"), StatusCode::BAD_REQUEST).await;
    let _ = callbacks.recv().await.unwrap();
    let request = flow.request(&both, "bound");
    let person = sessions.authenticate(request.headers()).unwrap();
    match flow {
        CallbackMode::Automatic => {
            let done = send(&app, request, StatusCode::SEE_OTHER).await;
            assert_eq!(done.headers()[header::LOCATION], "/provider-settings?oauth=returned");
        }
        CallbackMode::Manual => {
            let done = send(&app, request, StatusCode::NO_CONTENT).await;
            assert_eq!(
                done.headers()[header::LOCATION],
                "/provider-settings?oauth=returned&slot=work"
            );
            CallbackMode::Automatic.check_profiles(&app, &login_cookie).await;
            assert!(!done.headers().contains_key(header::SET_COOKIE));
            assert!(to_bytes(done.into_body(), 1024).await.unwrap().is_empty());
        }
    }
    let forwarded = callbacks.recv().await.unwrap();
    assert!(forwarded.cookie_header.as_deref() == Some(provider_cookie));
    let session = forwarded.session.unwrap();
    assert_eq!(session.tenant_account_id(), tenant.to_string());
    assert_eq!(session.principal_id(), person.principal_id().as_str());
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep gateway scenarios grouped under the OAuth test directory"
    )
)]
#[path = "oauth_tests/gateway_tests.rs"]
mod gateway_tests;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep gateway scenarios grouped under the OAuth test directory"
    )
)]
#[path = "oauth_tests/local_gateway_tests/mod.rs"]
mod local_gateway_tests;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep gateway scenarios grouped under the OAuth test directory"
    )
)]
#[path = "oauth_tests/local_stack_tests.rs"]
mod local_stack_tests;
#[path = "../../../../../../../credential/trogon-secrets-service/tests/support/managed_broker.rs"]
mod managed_broker;
