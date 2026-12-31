use super::*;
use crate::console::{
    authentication::{Authenticator, bearer_contract},
    oauth, proxy_router,
};
use a2a_auth_callout::credentials::oidc::JwksOidcVerifier;
use trogon_dashboard_auth::{DashboardAuthentication, proxy::TrustedProxy};
use trogon_oidc::{AuthConfig, JwtConfig};

#[test]
fn relay_refuses_to_drop_an_authentication_mode_audience_or_token_header() {
    let issuer = "https://identity.example/realms/console";
    let direct = AuthConfig::direct_oidc(issuer, CLIENT, format!("{CONSOLE}/auth/callback"), None, ["openid"]).unwrap();
    let bearer = JwtConfig::try_new(issuer, [CLIENT]).unwrap();
    let proxy = AuthConfig::trusted_proxy(issuer, CLIENT, "X-Forwarded-Access-Token", ["127.0.0.1/32"]).unwrap();
    for settings in [
        direct.with_bearer(bearer.clone()).unwrap(),
        proxy.clone().with_bearer(bearer).unwrap(),
        proxy,
        AuthConfig::jwt_only(issuer, [CLIENT, "another-api"]).unwrap(),
    ] {
        assert!(bearer_contract(&settings, CONSOLE).is_err());
    }
}

fn verified_proxy(issuer: &Issuer, relay: &Relay, config: &DashboardAuthentication) -> TrustedProxy {
    let verifier = JwksOidcVerifier::with_static_jwks(
        OidcIssuerUrl::parse(&issuer.issuer).unwrap(),
        vec![CLIENT.to_owned()],
        serde_json::from_value(signing_keys(issuer)).unwrap(),
    );
    TrustedProxy::with_verifier(config, relay.tenant.as_str(), Arc::new(verifier)).unwrap()
}

fn proxy_app(issuer: &Issuer, relay: Relay, oauth: Option<oauth::Personal>) -> Router {
    let settings = AuthConfig::trusted_proxy(&issuer.issuer, CLIENT, "Authorization", ["127.0.0.1/32"]).unwrap();
    let config = bearer_contract(&settings, CONSOLE).unwrap();
    let auth = Authenticator::External(verified_proxy(issuer, &relay, &config));
    proxy_router(
        public_origin(CONSOLE).unwrap(),
        config.public_view(),
        auth,
        oauth,
        relay,
    )
}

fn jwt_app(issuer: &Issuer, relay: Relay, oauth: Option<oauth::Personal>) -> Router {
    let settings = AuthConfig::jwt_only(&issuer.issuer, [CLIENT]).unwrap();
    let config = bearer_contract(&settings, CONSOLE).unwrap();
    let auth = Authenticator::JwtOnly(verified_proxy(issuer, &relay, &config));
    proxy_router(
        public_origin(CONSOLE).unwrap(),
        config.public_view(),
        auth,
        oauth,
        relay,
    )
}

fn proxy_claims(issuer: &Issuer) -> Value {
    let mut body = claims(&issuer.issuer, UNIX_EPOCH.elapsed().unwrap().as_secs());
    body["sid"] = json!("first-session");
    body["preferred_username"] = json!("Reader");
    body
}

fn authorized(mut request: Request<Body>, token: &str) -> Request<Body> {
    let mut bearer = format!("Bearer {token}").parse::<header::HeaderValue>().unwrap();
    bearer.set_sensitive(true);
    request.headers_mut().append(header::AUTHORIZATION, bearer);
    request
}

fn tagged(mut request: Request<Body>, tag: &str) -> Request<Body> {
    request.headers_mut().append("trogonai-session", tag.parse().unwrap());
    request
}

async fn session_tag(app: &Router, token: &str) -> String {
    let reply = send(app, authorized(get("/auth/session"), token), StatusCode::OK).await;
    let body = to_bytes(reply.into_body(), 4096).await.unwrap();
    let view: Value = serde_json::from_slice(&body).unwrap();
    view["sessionTag"].as_str().unwrap().to_owned()
}

async fn session_mismatch(app: &Router, request: Request<Body>) {
    let reply = send(app, request, StatusCode::CONFLICT).await;
    assert_eq!(reply.headers()["trogonai-session"], "mismatch");
    assert!(!reply.headers().contains_key(header::LOCATION));
}

fn get(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).unwrap()
}

#[tokio::test]
async fn proxy_publishes_external_authentication_and_only_a_verified_public_session() {
    let issuer = Issuer::new().await;
    let tenant = tenant();
    let relay = Relay {
        tenant: tenant.clone(),
        nats: NatsConfig::from_url("nats://localhost:4222"),
    };
    let app = proxy_app(&issuer, relay, None);
    for path in [WELL_KNOWN_AUTHENTICATION_PATH, AUTHENTICATION_CONFIG_PATH] {
        let reply = send(&app, get(&format!("{path}?v=1")), StatusCode::OK).await;
        let body = to_bytes(reply.into_body(), 4096).await.unwrap();
        let config: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(config["spec"]["session"]["kind"], "external");
        assert_eq!(config["spec"]["methods"][0]["kind"], "trusted-proxy");
        assert_eq!(
            config["spec"]["methods"][0]["spec"]["token"]["spec"]["issuer"],
            issuer.issuer
        );
        assert_eq!(
            config["spec"]["methods"][0]["spec"]["token"]["spec"]["audience"],
            CLIENT
        );
    }
    for path in ["/auth/login", "/auth/logout"] {
        let mut request = post(path, "other=1");
        request
            .headers_mut()
            .insert(header::CONTENT_TYPE, "application/proto".parse().unwrap());
        let reply = send(&app, request, StatusCode::NOT_FOUND).await;
        assert!(!reply.headers().contains_key(header::SET_COOKIE));
    }
    send(&app, get("/auth/callback"), StatusCode::NOT_FOUND).await;
    let session = || get("/auth/session");
    let claims = proxy_claims(&issuer);
    let token = sign(&issuer, &claims);
    let mut untrusted = session();
    untrusted
        .headers_mut()
        .insert("x-forwarded-user", "administrator".parse().unwrap());
    send(&app, untrusted, StatusCode::UNAUTHORIZED).await;
    let duplicate = authorized(authorized(session(), &token), &token);
    send(&app, duplicate, StatusCode::UNAUTHORIZED).await;
    send(
        &app,
        authorized(session(), &format!("{token}x")),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    for (field, invalid) in [
        ("iss", json!("https://other.example")),
        ("aud", json!("other")),
        ("exp", json!(1)),
    ] {
        let mut bad = claims.clone();
        bad[field] = invalid;
        send(
            &app,
            authorized(session(), &sign(&issuer, &bad)),
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
    let reply = send(&app, authorized(session(), &token), StatusCode::OK).await;
    assert!(!reply.headers().contains_key(header::SET_COOKIE));
    assert!(!reply.headers().contains_key(header::AUTHORIZATION));
    let body = to_bytes(reply.into_body(), 4096).await.unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 7);
    assert_eq!(value["external"], true);
    assert_eq!(value["issuer"], issuer.issuer);
    assert_eq!(value["subject"], claims["sub"]);
    let member = a2a_auth_callout::TenantMembership::for_oidc_subject(
        a2a_auth_callout::TenantAccount::parse(tenant.as_str()).unwrap(),
        &OidcIssuerUrl::parse(&issuer.issuer).unwrap(),
        &a2a_auth_callout::jwt::ExternalSubject::new(claims["sub"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(value["principal"], member.principal().id().as_str());
    assert_eq!(value["displayName"], "Reader");
    assert_eq!(value["expiresAtMs"], claims["exp"].as_u64().unwrap() * 1000);
    let tag = value["sessionTag"].as_str().unwrap();
    assert!(!tag.is_empty());
    let current = || tagged(authorized(session(), &token), tag);
    send(&app, current(), StatusCode::OK).await;
    session_mismatch(&app, tagged(current(), tag)).await;
    session_mismatch(&app, tagged(authorized(session(), &token), "stale")).await;
    for hidden in [&token[..], claims["sid"].as_str().unwrap()] {
        assert!(!body.windows(hidden.len()).any(|part| part == hidden.as_bytes()));
    }
}

#[tokio::test]
async fn jwt_only_accepts_bearers_without_publishing_a_session_and_refuses_a_stale_page() {
    let issuer = Issuer::new().await;
    let relay = Relay {
        tenant: tenant(),
        nats: NatsConfig::from_url("nats://localhost:4222"),
    };
    let app = jwt_app(&issuer, relay, None);
    let reply = send(&app, get(WELL_KNOWN_AUTHENTICATION_PATH), StatusCode::OK).await;
    let config: Value = serde_json::from_slice(&to_bytes(reply.into_body(), 4096).await.unwrap()).unwrap();
    let method = &config["spec"]["methods"][0];
    assert_eq!(method["kind"], "jwt-only");
    assert_eq!(method["spec"]["issuer"], issuer.issuer);
    assert_eq!(method["spec"]["audience"], CLIENT);
    for path in ["/auth/login", "/auth/callback", "/auth/logout", "/auth/session"] {
        send(&app, get(path), StatusCode::NOT_FOUND).await;
    }
    let token = sign(&issuer, &proxy_claims(&issuer));
    send(&app, authorized(get("/auth/session"), &token), StatusCode::NOT_FOUND).await;
    // This relay has no provider policy, so an admitted caller finds no status.
    let status = || post("/auth/provider/status", "");
    send(&app, status(), StatusCode::UNAUTHORIZED).await;
    send(&app, authorized(status(), &token), StatusCode::NOT_FOUND).await;
    session_mismatch(&app, tagged(authorized(status(), &token), "stale")).await;
}

#[tokio::test]
async fn proxy_and_direct_login_share_project_grants_but_never_credentials() {
    let f = browser_fixture().await;
    let app = proxy_app(
        &f.issuer,
        Relay {
            tenant: f.tenant.clone(),
            nats: f.relay_nats,
        },
        None,
    );
    let active = login(&f.app, &f.issuer, "other=1", "person.example").await;
    let person = f.sessions.authenticate(post("/", &active).headers()).unwrap();
    let mut claims = proxy_claims(&f.issuer);
    let token = sign(&f.issuer, &claims);
    send(&app, query(&active, "project-a"), StatusCode::UNAUTHORIZED).await;
    send(
        &f.app,
        authorized(query("other=1", "project-a"), &token),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let lookup = |project| authorized(query("other=1", project), &token);
    let tag = session_tag(&app, &token).await;
    session_mismatch(&app, tagged(lookup("project-a"), "stale")).await;
    session_mismatch(&app, tagged(tagged(lookup("project-a"), &tag), &tag)).await;
    let mut foreign = lookup("project-a");
    foreign.headers_mut().remove(header::ORIGIN);
    send(&app, foreign, StatusCode::FORBIDDEN).await;
    let reference = "A".repeat(43);
    publish_entry(&inventory(&f.client).await, &f.tenant, "project-a", &reference).await;
    let access = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        access.path(),
        format!(
            "[[readers]]\ntenant = '{}'\nperson = '{}'\nproject = 'project-a'\n",
            f.tenant,
            person.id()
        ),
    )
    .unwrap();
    let service = credential_directory::serve(&f.client, access.path().to_owned())
        .await
        .unwrap();
    for (router, request) in [
        (&app, tagged(lookup("project-a"), &tag)),
        (&f.app, query(&active, "project-a")),
    ] {
        let reply = send(router, request, StatusCode::OK).await;
        let body = to_bytes(reply.into_body(), 1024).await.unwrap();
        let result = ListEligibleCredentialsResponse::decode_from_slice(&body).unwrap();
        assert!(result.secret_refs == [reference.as_str()]);
    }
    send(&app, lookup("project-b"), StatusCode::FORBIDDEN).await;
    claims["sub"] = json!("other.example");
    let other_user = authorized(query(&active, "project-a"), &sign(&f.issuer, &claims));
    session_mismatch(
        &app,
        tagged(authorized(query(&active, "project-a"), &sign(&f.issuer, &claims)), &tag),
    )
    .await;
    send(&app, other_user, StatusCode::FORBIDDEN).await;
    std::fs::write(access.path(), "readers = []").unwrap();
    send(&app, lookup("project-a"), StatusCode::FORBIDDEN).await;
    service.stop().await.unwrap();
}

#[tokio::test]
async fn expired_proxy_session_cannot_receive_a_pending_credential_reply() {
    let f = browser_fixture().await;
    let app = proxy_app(
        &f.issuer,
        Relay {
            tenant: f.tenant,
            nats: f.relay_nats,
        },
        None,
    );
    let mut requests = f.client.subscribe(f.subject).await.unwrap();
    f.client.flush().await.unwrap();
    let mut claims = proxy_claims(&f.issuer);
    let expiry = UNIX_EPOCH.elapsed().unwrap().as_secs() + 3;
    claims["exp"] = json!(expiry);
    let request = authorized(query("other=1", "project-a"), &sign(&f.issuer, &claims));
    let reference = "A".repeat(43);
    let (reply, ()) = tokio::join!(send(&app, request, StatusCode::UNAUTHORIZED), async {
        let request = tokio::time::timeout(Duration::from_secs(5), requests.next())
            .await
            .unwrap()
            .unwrap();
        let remaining = Duration::from_secs(expiry).saturating_sub(UNIX_EPOCH.elapsed().unwrap());
        tokio::time::sleep(remaining).await;
        let late = ListEligibleCredentialsResponse {
            credential_options: vec![],
            secret_refs: vec![reference.clone()],
        };
        f.client
            .publish(request.reply.unwrap(), late.encode_to_vec().into())
            .await
            .unwrap();
    });
    let body = to_bytes(reply.into_body(), 1024).await.unwrap();
    assert!(!body.windows(reference.len()).any(|part| part == reference.as_bytes()));
}

#[tokio::test]
async fn provider_operations_require_the_proxy_and_original_origin_and_only_forward_the_connector_cookie() {
    let issuer = Issuer::new().await;
    let tenant = tenant();
    let (server, oauth, mut callbacks) = oauth::tests::fixture(&tenant).await;
    let relay = Relay {
        tenant: tenant.clone(),
        nats: NatsConfig::from_url(server.address()).with_tls(NatsTls::Disabled),
    };
    let app = proxy_app(&issuer, relay, Some(oauth));
    let token = sign(&issuer, &proxy_claims(&issuer));
    for path in [
        "/auth/provider/status",
        "/auth/provider/test",
        "/auth/provider/connect",
        "/auth/provider/reconnect",
        "/auth/provider/disconnect",
    ] {
        send(&app, post(path, "other=1"), StatusCode::UNAUTHORIZED).await;
        session_mismatch(&app, tagged(authorized(post(path, "other=1"), &token), "stale")).await;
        let mut foreign = authorized(post(path, "other=1"), &token);
        foreign.headers_mut().append(header::ORIGIN, CONSOLE.parse().unwrap());
        send(&app, foreign, StatusCode::FORBIDDEN).await;
    }
    let tag = session_tag(&app, &token).await;
    let status = authorized(post("/auth/provider/status", "other=1"), &token);
    send(&app, tagged(status, &tag), StatusCode::OK).await;
    let form = |path, body: String| {
        let mut request = authorized(post(path, "other=1"), &token);
        request.headers_mut().insert(
            header::CONTENT_TYPE,
            "application/x-www-form-urlencoded".parse().unwrap(),
        );
        *request.body_mut() = Body::from(body);
        request
    };
    for path in ["/auth/provider/connect", "/auth/provider/reconnect"] {
        session_mismatch(&app, form(path, "sessionTag=stale".into())).await;
        session_mismatch(&app, form(path, format!("sessionTag={tag}&sessionTag={tag}"))).await;
    }
    let connect = form("/auth/provider/connect", format!("sessionTag={tag}&slot=default"));
    let response = send(&app, connect, StatusCode::SEE_OTHER).await;
    let provider_cookie = cookie(&response);
    let cookies = format!("other=1; {provider_cookie}");
    let manual = |cookies| {
        let mut request = post("/auth/provider/callback", cookies);
        request
            .headers_mut()
            .insert(header::CONTENT_TYPE, "text/plain".parse().unwrap());
        *request.body_mut() = Body::from(format!(
            "{CONSOLE}/auth/provider/callback?state=bound&code=fixture%2Bcode%3D"
        ));
        request
    };
    session_mismatch(&app, tagged(authorized(manual(&cookies), &token), "stale")).await;
    send(&app, manual(&cookies), StatusCode::BAD_REQUEST).await;
    send(&app, authorized(manual("other=1"), &token), StatusCode::BAD_REQUEST).await;
    assert!(callbacks.try_recv().is_err());
    send(&app, authorized(manual(&cookies), &token), StatusCode::NO_CONTENT).await;
    let forwarded = callbacks.recv().await.unwrap();
    assert!(forwarded.cookie_header.as_deref() == Some(provider_cookie));
    let session = forwarded.session.unwrap();
    assert_eq!(session.tenant_account_id(), tenant.as_str());
    let member = TenantMembership::for_oidc_subject(
        a2a_auth_callout::TenantAccount::parse(tenant.as_str()).unwrap(),
        &OidcIssuerUrl::parse(&issuer.issuer).unwrap(),
        &ExternalSubject::new("person.example").unwrap(),
    )
    .unwrap();
    assert_eq!(session.principal_id(), member.principal().principal_id().as_str());
}

#[derive(Default)]
struct PendingConsent(std::sync::OnceLock<(SubjectPrincipal, [u8; 32])>);

#[async_trait::async_trait]
impl oauth::Enrollment for PendingConsent {
    async fn start(
        &self,
        person: &SubjectPrincipal,
        _slot: &str,
        _intent: oauth::EnrollmentIntent,
        binding: [u8; 32],
    ) -> Result<String, StatusCode> {
        self.0
            .set((person.clone(), binding))
            .map_err(|_| StatusCode::CONFLICT)?;
        Ok("https://identity.example.org/authorize".into())
    }

    async fn finish(&self, person: &SubjectPrincipal, binding: [u8; 32], receipt: &str) -> Result<(), StatusCode> {
        if receipt == "granted"
            && self
                .0
                .get()
                .is_some_and(|(owner, digest)| owner == person && *digest == binding)
        {
            Ok(())
        } else {
            Err(StatusCode::BAD_REQUEST)
        }
    }
}

#[tokio::test]
async fn proxy_consent_requires_the_same_signed_session_across_token_refresh() {
    let issuer = Issuer::new().await;
    let tenant = tenant();
    let (server, mut oauth, _callbacks) = oauth::tests::fixture(&tenant).await;
    oauth.enrollment = Some(Arc::new(PendingConsent::default()));
    let relay = Relay {
        tenant,
        nats: NatsConfig::from_url(server.address()).with_tls(NatsTls::Disabled),
    };
    let app = proxy_app(&issuer, relay, Some(oauth));
    let mut claims = proxy_claims(&issuer);
    let mut request = post("/auth/provider/connect", "other=1");
    request.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/x-www-form-urlencoded".parse().unwrap(),
    );
    let tag = session_tag(&app, &sign(&issuer, &claims)).await;
    *request.body_mut() = Body::from(format!("slot=default&intent=register&sessionTag={tag}"));
    send(
        &app,
        authorized(request, &sign(&issuer, &claims)),
        StatusCode::SEE_OTHER,
    )
    .await;
    let callback = || get("/auth/provider/callback?receipt=granted");
    send(&app, callback(), StatusCode::BAD_REQUEST).await;
    session_mismatch(&app, tagged(authorized(callback(), &sign(&issuer, &claims)), "stale")).await;
    for field in ["sid", "sub"] {
        let mut switched = claims.clone();
        switched[field] = json!("other");
        send(
            &app,
            authorized(callback(), &sign(&issuer, &switched)),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    claims["jti"] = json!("renewed");
    send(
        &app,
        authorized(callback(), &sign(&issuer, &claims)),
        StatusCode::SEE_OTHER,
    )
    .await;
}
