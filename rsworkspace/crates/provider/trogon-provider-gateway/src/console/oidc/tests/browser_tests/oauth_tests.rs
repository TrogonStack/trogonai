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

#[tokio::test]
async fn signed_in_person_starts_consent_and_only_connector_cookie_reaches_callback_service() {
    let tenant = tenant();
    let issuer = Issuer::new().await;
    let oidc = issuer.discover(issuer.metadata(), &tenant).await.unwrap();
    let (server, oauth, mut callbacks) = crate::console::oauth::tests::fixture(&tenant).await;
    let sessions = Sessions::default();
    let app = router(
        Console {
            origin: public_origin(CONSOLE).unwrap(),
            oidc,
            sessions: sessions.clone(),
            oauth: Some(oauth),
        },
        Relay {
            tenant: tenant.clone(),
            nats: NatsConfig::from_url(server.address()).with_tls(NatsTls::Disabled),
        },
    );
    let login_cookie = login(&app, &issuer, "other=1", "person.example").await;
    let reply = send(
        &app,
        provider_post("/auth/provider/connect", &login_cookie),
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
    let callback = |cookies: &str, state: &str| {
        Request::get(format!("/auth/provider/callback?state={state}&error=access_denied"))
            .header(header::COOKIE, cookies)
            .body(Body::empty())
            .unwrap()
    };
    send(&app, callback(&login_cookie, "bound"), StatusCode::BAD_REQUEST).await;
    send(&app, callback(provider_cookie, "bound"), StatusCode::BAD_REQUEST).await;
    assert!(callbacks.try_recv().is_err());
    send(&app, callback(&both, "unknown"), StatusCode::BAD_REQUEST).await;
    let _ = callbacks.recv().await.unwrap();
    let request = callback(&both, "bound");
    let person = sessions.authenticate(request.headers()).unwrap();
    let done = send(&app, request, StatusCode::SEE_OTHER).await;
    assert_eq!(done.headers()[header::LOCATION], "/provider-settings?oauth=returned");
    let forwarded = callbacks.recv().await.unwrap();
    assert!(forwarded.cookie_header.as_deref() == Some(provider_cookie));
    let session = forwarded.session.unwrap();
    assert_eq!(session.tenant_account_id(), tenant.to_string());
    assert_eq!(session.principal_id(), person.principal_id().as_str());
}
