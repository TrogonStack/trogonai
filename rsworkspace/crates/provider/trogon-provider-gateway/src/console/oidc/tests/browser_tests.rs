use a2a_auth_callout::{TenantMembership, jwt::ExternalSubject};
use async_nats::jetstream;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
    response::Response,
};
use buffa::Message;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use trogon_dashboard_auth::{AUTHENTICATION_CONFIG_PATH, WELL_KNOWN_AUTHENTICATION_PATH};
use trogon_model_access::provider_connection::custody_inventory::{CustodyEntry, ProviderCustodyInventory};
use trogon_nats::{Location, NKeySeed, NatsAuth, NatsConfig, NatsTls, test_support::TlsTestServer};
use trogonai_proto::model_access::provider_management::v1alpha1::{
    ListEligibleCredentialsRequest, ListEligibleCredentialsResponse,
};

use super::*;
use crate::console::{Console, Relay, public_origin, router};
use crate::credential_directory;

#[derive(Clone, Copy)]
struct ProviderFixture {
    endpoint: &'static str,
    catalog: &'static str,
    model: &'static str,
    url: &'static str,
    kind: &'static str,
}

const OPENAI: ProviderFixture = ProviderFixture {
    endpoint: "openai",
    catalog: "gpt-4.1",
    model: "gpt-4.1-2025-04-14",
    url: "https://api.openai.com/v1",
    kind: "openai_responses_bearer_activation_v3",
};

const BEDROCK: ProviderFixture = ProviderFixture {
    endpoint: "bedrock-us-east-1",
    catalog: "nova-micro",
    model: "amazon.nova-micro-v1:0",
    url: "https://bedrock-runtime.us-east-1.amazonaws.com",
    kind: "bedrock_converse_bearer_activation_v2",
};

const METHOD_PATH: &str =
    "/trogonai.model_access.provider_management.v1alpha1.ProviderCredentialService/ListEligibleCredentials";

fn cookie(response: &Response) -> &str {
    response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
}

fn post(path: &str, cookie: &str) -> Request<Body> {
    Request::post(path)
        .header(header::ORIGIN, CONSOLE)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

fn query(cookie: &str, project: &str) -> Request<Body> {
    lookup_request(
        cookie,
        &ListEligibleCredentialsRequest {
            parent_node_id: project.to_owned(),
            provider_id: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
        },
    )
}

fn lookup_request(cookie: &str, payload: &ListEligibleCredentialsRequest) -> Request<Body> {
    Request::post(METHOD_PATH)
        .header(header::ORIGIN, CONSOLE)
        .header(header::COOKIE, cookie)
        .header("x-a2a-caller-id", "ignored")
        .header(header::CONTENT_TYPE, "application/proto")
        .header("connect-protocol-version", "1")
        .body(Body::from(payload.encode_to_vec()))
        .unwrap()
}

async fn send(app: &Router, request: Request<Body>, status: StatusCode) -> Response {
    let reply = app.clone().oneshot(request).await.unwrap();
    assert_eq!(reply.status(), status);
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(reply.headers()[header::REFERRER_POLICY], "no-referrer");
    reply
}

async fn login(app: &Router, issuer: &Issuer, previous: &str, subject: &str) -> String {
    let login = send(app, post("/auth/login", previous), StatusCode::SEE_OTHER).await;
    let location = Url::parse(login.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let params: std::collections::BTreeMap<_, _> = location.query_pairs().collect();
    assert_eq!(params["prompt"], "select_account");
    let (jwt, jwks, _) = signed_login(issuer, &params["nonce"], subject);
    let code = KeyPair::new_user().public_key();
    let callback = || {
        Request::get(format!("/auth/callback?code={code}&state={}", params["state"]))
            .header(header::COOKIE, cookie(&login))
            .body(Body::empty())
            .unwrap()
    };
    let (active, body) = issuer
        .answer_login(send(app, callback(), StatusCode::SEE_OTHER), &jwt, jwks)
        .await;
    let form: std::collections::BTreeMap<_, _> = url::form_urlencoded::parse(&body).collect();
    assert!(form["code"] == code.as_str());
    assert!(URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())) == params["code_challenge"]);
    assert_eq!(active.headers()[header::LOCATION], "/provider-settings");
    assert!(cookie(&active) != cookie(&login));
    send(app, callback(), StatusCode::UNAUTHORIZED).await;
    cookie(&active).to_owned()
}

async fn inventory(client: &async_nats::Client) -> ProviderCustodyInventory {
    let js = jetstream::new(client.clone());
    js.create_stream(jetstream::stream::Config {
        name: "PROVIDER_CREDENTIAL_CUSTODY".to_owned(),
        subjects: vec!["model-access.custody.credentials.*.*".to_owned()],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    })
    .await
    .unwrap();
    ProviderCustodyInventory::open(&js).await.unwrap()
}

async fn publish_entry(
    inventory: &ProviderCustodyInventory,
    tenant: &TenantAccount,
    project: &str,
    reference: &str,
) -> String {
    let credential = uuid::Uuid::new_v4().to_string();
    let entry: CustodyEntry = serde_json::from_value(json!({
        "tenant":tenant.as_str(),"secret_ref":reference,"provider_id":"openai","parent_node_id":project,
        "base_url":"https://api.openai.com/v1","credential_owner":project,"credential_id":credential
    }))
    .unwrap();
    inventory.publish(entry).await.unwrap();
    credential
}

struct BrowserFixture {
    _server: TlsTestServer,
    issuer: Issuer,
    tenant: TenantAccount,
    client: async_nats::Client,
    subject: String,
    relay_nats: NatsConfig,
    sessions: ConsoleIdentity,
    app: Router,
}

async fn browser_fixture() -> BrowserFixture {
    let issuer = Issuer::new().await;
    let tenant = tenant();
    let sessions = issuer.discover(issuer.metadata(), &tenant).await.unwrap();
    let operator = KeyPair::new_user();
    let relay = KeyPair::new_user();
    let subject = format!("{tenant}.model_access.v1.person.*.ProviderCredentialService.ListEligibleCredentials");
    let enrollment = format!("{tenant}.model_access.v1.person.*.ProviderEnrollmentService.EnrollApprovedCredential");
    let status = format!("{tenant}.model_access.v1.person.*.ProviderConnectionStatusService.GetConnectionStatus");
    let register = format!("{tenant}.model_access.v1.person.*.ProviderRegistrationService.RegisterConnection");
    let validate = format!("{tenant}.model_access.v1.person.*.ProviderValidationService.ValidateConnection");
    let activate = format!("{tenant}.model_access.v1.person.*.ProviderActivationService.ActivateConnection");
    let revoke = format!("{tenant}.model_access.v1.person.*.ProviderRevocationService.RevokeConnection");
    let turn = format!("{tenant}.model_access.v1.person.*.ProviderSessionService.RunSessionTurn");
    let users = json!([
        {"nkey":operator.public_key()},
        {"nkey":relay.public_key(), "permissions":{"publish":[subject,enrollment,status,register,validate,activate,revoke,turn],"subscribe":[format!("_INBOX.{tenant}.person.*.>")]}}
    ]);
    let server = TlsTestServer::start_with_configuration(&format!(
        "jetstream {{store_dir: \"/data\"}}\nauthorization {{users: {users}}}"
    ))
    .await;
    let config = |identity: &KeyPair| {
        NatsConfig::new(
            vec![server.address().to_string()],
            NatsAuth::NKey(NKeySeed::parse(&identity.seed().unwrap()).unwrap()),
        )
        .with_tls(NatsTls::Enabled {
            ca: Some(Location::Path(server.ca())),
            client_cert: None,
        })
    };
    let client = trogon_provider_gateway::operator::connect_operator(&config(&operator))
        .await
        .unwrap();
    let relay_nats = config(&relay);
    let app = router(
        Console {
            origin: public_origin(CONSOLE).unwrap(),
            oauth: None,
            sessions: sessions.clone(),
        },
        None,
        Relay {
            tenant: tenant.clone(),
            nats: relay_nats.clone(),
        },
    );
    BrowserFixture {
        _server: server,
        relay_nats,
        issuer,
        tenant,
        client,
        subject,
        sessions,
        app,
    }
}

#[tokio::test]
async fn console_session_requires_same_origin_and_a_live_oidc_login() {
    let BrowserFixture {
        _server, issuer, app, ..
    } = browser_fixture().await;
    let path = "/auth/session";
    send(&app, post(path, "other=1"), StatusCode::UNAUTHORIZED).await;
    let pending = send(&app, post("/auth/login", "other=1"), StatusCode::SEE_OTHER).await;
    send(&app, post(path, cookie(&pending)), StatusCode::UNAUTHORIZED).await;
    let active = login(&app, &issuer, cookie(&pending), "person.example").await;
    let mut foreign = post(path, &active);
    foreign.headers_mut().append(header::ORIGIN, CONSOLE.parse().unwrap());
    send(&app, foreign, StatusCode::FORBIDDEN).await;
    let verified = send(&app, post(path, &active), StatusCode::NO_CONTENT).await;
    let seconds = verified.headers()["x-trogonai-session-seconds"]
        .to_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!((1..=3600).contains(&seconds));
    assert!(!verified.headers().contains_key(header::SET_COOKIE));
    send(&app, post("/auth/logout", &active), StatusCode::NO_CONTENT).await;
    send(&app, post(path, &active), StatusCode::UNAUTHORIZED).await;
}

#[tokio::test]
async fn public_auth_config_returns_only_browser_safe_configuration() {
    let fixture = browser_fixture().await;
    for path in [WELL_KNOWN_AUTHENTICATION_PATH, AUTHENTICATION_CONFIG_PATH] {
        let response = send(
            &fixture.app,
            Request::get(path).body(Body::empty()).unwrap(),
            StatusCode::OK,
        )
        .await;
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["kind"], "DashboardAuthentication", "{path}");
        assert_eq!(
            value["spec"]["methods"][0]["spec"]["issuer"],
            fixture.sessions.issuer(),
            "{path}"
        );
        assert_eq!(value["spec"]["methods"][0]["kind"], "oidc", "{path}");
        assert_eq!(value["spec"]["methods"][0]["spec"]["clientId"], CLIENT, "{path}");
        assert_eq!(
            value["spec"]["methods"][0]["spec"]["scopeSource"], "effective",
            "{path}"
        );
        assert!(
            value["spec"]["methods"][0]["spec"].get("clientSecretRef").is_none(),
            "{path}"
        );
    }
}

#[tokio::test]
async fn signed_in_browser_reads_authorized_custody_handles_and_logout_cancels_pending_replies() {
    let BrowserFixture {
        _server,
        issuer,
        tenant,
        client,
        subject,
        sessions,
        app,
        ..
    } = browser_fixture().await;
    let reference = "A".repeat(43);
    let credential = publish_entry(&inventory(&client).await, &tenant, "project-a", &reference).await;
    let mut foreign = post("/auth/login", "other=1");
    foreign.headers_mut().remove(header::ORIGIN);
    send(&app, foreign, StatusCode::FORBIDDEN).await;
    send(&app, query("other=1", "project-a"), StatusCode::UNAUTHORIZED).await;
    let active = login(&app, &issuer, "other=1", "person.example").await;
    let mut foreign_logout = post("/auth/logout", &active);
    foreign_logout
        .headers_mut()
        .insert(header::ORIGIN, "https://other.example".parse().unwrap());
    send(&app, foreign_logout, StatusCode::FORBIDDEN).await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, active.parse().unwrap());
    let person = sessions.authenticate(&headers).unwrap();
    let access = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        access.path(),
        format!(
            "[[readers]]\ntenant = '{tenant}'\nperson = '{}'\nproject = 'project-a'\n",
            person.id()
        ),
    )
    .unwrap();
    let service = credential_directory::serve(&client, access.path().to_owned())
        .await
        .unwrap();
    status_tests::check_history(&app, &client, &active, &tenant, &person, &credential, OPENAI).await;
    enrollment::check_relay(&app, &client, &active, &tenant, &person, &reference).await;
    let mut foreign = query(&active, "project-a");
    foreign.headers_mut().append(header::ORIGIN, CONSOLE.parse().unwrap());
    send(&app, foreign, StatusCode::FORBIDDEN).await;
    let ok = send(&app, query(&active, "project-a"), StatusCode::OK).await;
    let mut bytes = to_bytes(ok.into_body(), 1024).await.unwrap();
    assert_eq!(
        ListEligibleCredentialsResponse::decode(&mut bytes).unwrap().secret_refs,
        std::slice::from_ref(&reference)
    );
    send(&app, query(&active, "project-b"), StatusCode::FORBIDDEN).await;
    std::fs::write(access.path(), "readers = []").unwrap();
    send(&app, query(&active, "project-a"), StatusCode::FORBIDDEN).await;
    service.stop().await.unwrap();

    let mut requests = client.subscribe(subject).await.unwrap();
    client.flush().await.unwrap();
    let (_, ()) = tokio::join!(
        send(&app, query(&active, "project-a"), StatusCode::UNAUTHORIZED),
        async {
            let request = tokio::time::timeout(Duration::from_secs(5), requests.next())
                .await
                .unwrap()
                .unwrap();
            send(&app, post("/auth/logout", &active), StatusCode::NO_CONTENT).await;
            let late = ListEligibleCredentialsResponse {
                credential_options: vec![],
                secret_refs: vec![reference],
            };
            client
                .publish(request.reply.unwrap(), late.encode_to_vec().into())
                .await
                .unwrap();
        }
    );
    send(&app, query(&active, "project-a"), StatusCode::UNAUTHORIZED).await;
}

#[tokio::test]
async fn board_credential_is_the_signed_in_persons_own_token_until_logout() {
    let BrowserFixture {
        _server, issuer, app, ..
    } = browser_fixture().await;
    send(&app, post("/internal/board-credential", ""), StatusCode::UNAUTHORIZED).await;
    let active = login(&app, &issuer, "other=1", "person.example").await;

    let mut foreign = post("/internal/board-credential", &active);
    foreign
        .headers_mut()
        .insert(header::ORIGIN, "https://other.example".parse().unwrap());
    send(&app, foreign, StatusCode::FORBIDDEN).await;
    let mut unmarked = post("/internal/board-credential", &active);
    unmarked.headers_mut().remove(header::ORIGIN);
    send(&app, unmarked, StatusCode::FORBIDDEN).await;

    let reply = send(&app, post("/internal/board-credential", &active), StatusCode::OK).await;
    let body = to_bytes(reply.into_body(), 64 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    let principal = body["principal"].as_str().unwrap();
    assert_eq!(principal.len(), 32);
    assert_ne!(principal, "person.example");
    let token = body["token"].as_str().unwrap();
    let payload = token.split('.').nth(1).unwrap();
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
    assert_eq!(claims["sub"], "person.example");
    assert_eq!(claims["aud"], CLIENT);

    send(&app, post("/auth/logout", &active), StatusCode::NO_CONTENT).await;
    send(
        &app,
        post("/internal/board-credential", &active),
        StatusCode::UNAUTHORIZED,
    )
    .await;
}

#[test]
fn only_canonical_https_origins_can_be_configured() {
    assert!(public_origin(CONSOLE).is_ok());
    for invalid in [
        "http://console.example",
        "https://console.example/",
        "https://console.example/path",
        "https://console.example?query",
        "https://console.example#fragment",
        "https://console.example:443",
    ] {
        assert!(public_origin(invalid).is_err());
    }
}

#[tokio::test]
async fn relay_returns_the_approved_options_of_header_key_providers() {
    let BrowserFixture {
        _server,
        issuer,
        tenant,
        client,
        sessions,
        app,
        ..
    } = browser_fixture().await;
    let active = login(&app, &issuer, "other=1", "person.example").await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, active.parse().unwrap());
    let person = sessions.authenticate(&headers).unwrap();
    let inventory = inventory(&client).await;
    let providers = [
        (
            "anthropic",
            "https://api.anthropic.com",
            "anthropic-messages",
            "claude-sonnet-4-5-20250929",
        ),
        (
            "google-gemini",
            "https://generativelanguage.googleapis.com/v1beta",
            "google-gemini",
            "gemini-2.5-flash",
        ),
    ];
    let mut registrations = String::new();
    for (provider, base_url, endpoint, model) in providers {
        let reference = URL_SAFE_NO_PAD.encode(Sha256::digest(provider));
        let entry: CustodyEntry = serde_json::from_value(json!({
            "tenant":tenant.as_str(),"secret_ref":reference,"provider_id":provider,"parent_node_id":"project-a",
            "base_url":base_url,"credential_owner":"project-a","credential_id":uuid::Uuid::new_v4().to_string()
        }))
        .unwrap();
        inventory.publish(entry).await.unwrap();
        registrations += &format!(
            "[[registrations]]\ntenant = '{tenant}'\nperson = '{}'\nproject = 'project-a'\nconnection_id = '{provider}-main'\nbinding_id = 'binding-{provider}'\nsecret_ref = '{reference}'\nserved_model = '{model}'\nendpoint = '{endpoint}'\ncatalog_model_id = 'catalog-model'\ncatalog_version = 'v1'\ncatalog_definition_sha256 = '{}'\n",
            person.id(),
            "a".repeat(64),
        );
    }
    // OpenAI stays reader-scoped: an approval beside the reader must not turn its references into options.
    let openai_reference = URL_SAFE_NO_PAD.encode(Sha256::digest(b"openai"));
    publish_entry(&inventory, &tenant, "project-a", &openai_reference).await;
    registrations += &format!(
        "[[registrations]]\ntenant = '{tenant}'\nperson = '{}'\nproject = 'project-a'\nconnection_id = 'openai-main'\nbinding_id = 'binding-openai'\nsecret_ref = '{openai_reference}'\nserved_model = 'gpt-4.1-2025-04-14'\nendpoint = 'openai'\ncatalog_model_id = 'catalog-model'\ncatalog_version = 'v1'\ncatalog_definition_sha256 = '{}'\n[[readers]]\ntenant = '{tenant}'\nperson = '{}'\nproject = 'project-a'\n",
        person.id(),
        "a".repeat(64),
        person.id(),
    );
    let access = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(access.path(), registrations).unwrap();
    let service = credential_directory::serve(&client, access.path().to_owned())
        .await
        .unwrap();
    for (provider, base_url, _, model) in providers {
        let scope = ListEligibleCredentialsRequest {
            parent_node_id: "project-a".into(),
            provider_id: provider.into(),
            base_url: base_url.into(),
        };
        let reply = send(&app, lookup_request(&active, &scope), StatusCode::OK).await;
        let body = to_bytes(reply.into_body(), 1024).await.unwrap();
        let result = ListEligibleCredentialsResponse::decode_from_slice(&body).unwrap();
        assert_eq!(result.secret_refs, [URL_SAFE_NO_PAD.encode(Sha256::digest(provider))]);
        assert_eq!(result.credential_options.len(), 1);
        assert_eq!(result.credential_options[0].served_model, model);
    }
    let reply = send(&app, query(&active, "project-a"), StatusCode::OK).await;
    let body = to_bytes(reply.into_body(), 1024).await.unwrap();
    let result = ListEligibleCredentialsResponse::decode_from_slice(&body).unwrap();
    assert_eq!(result.secret_refs, [openai_reference]);
    assert!(result.credential_options.is_empty());
    service.stop().await.unwrap();
}

#[tokio::test]
async fn switching_oidc_accounts_replaces_directory_access_and_discards_the_previous_reply() {
    let BrowserFixture {
        _server,
        issuer,
        tenant,
        client,
        subject,
        sessions,
        app,
        ..
    } = browser_fixture().await;
    let expected = |subject: &str| {
        TenantMembership::for_oidc_subject(
            a2a_auth_callout::TenantAccount::parse(tenant.as_str()).unwrap(),
            &OidcIssuerUrl::parse(issuer.issuer.as_str()).unwrap(),
            &ExternalSubject::new(subject).unwrap(),
        )
        .unwrap()
        .principal()
        .clone()
    };
    let first = expected("first.example");
    let second = expected("second.example");
    assert_ne!(first, second);
    let authenticated = |cookie: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        sessions.authenticate(&headers)
    };

    let directory = inventory(&client).await;
    let first_ref = URL_SAFE_NO_PAD.encode(Sha256::digest(b"project-a"));
    let second_ref = URL_SAFE_NO_PAD.encode(Sha256::digest(b"project-b"));
    publish_entry(&directory, &tenant, "project-a", &first_ref).await;
    publish_entry(&directory, &tenant, "project-b", &second_ref).await;
    let access = tempfile::NamedTempFile::new().unwrap();
    let grant = |person: &SubjectPrincipal, project: &str| {
        format!(
            "[[readers]]\ntenant = '{tenant}'\nperson = '{}'\nproject = '{project}'\n",
            person.id()
        )
    };
    std::fs::write(access.path(), grant(&first, "project-a") + &grant(&second, "project-b")).unwrap();
    let check_directory = async |cookie: &str, allowed: &str, denied: &str, reference: &str| {
        let service = credential_directory::serve(&client, access.path().to_owned())
            .await
            .unwrap();
        let ok = send(&app, query(cookie, allowed), StatusCode::OK).await;
        let bytes = to_bytes(ok.into_body(), 1024).await.unwrap();
        let entries = ListEligibleCredentialsResponse::decode_from_slice(&bytes).unwrap();
        assert!(entries.secret_refs == [reference]);
        send(&app, query(cookie, denied), StatusCode::FORBIDDEN).await;
        service.stop().await.unwrap();
    };
    let previous = login(&app, &issuer, "other=1", "first.example").await;
    assert_eq!(authenticated(&previous).as_ref(), Some(&first));
    check_directory(&previous, "project-a", "project-b", &first_ref).await;

    // Complete the replacement login while the first person's directory reply is pending.
    let mut requests = client.subscribe(subject).await.unwrap();
    client.flush().await.unwrap();
    let (stale, current) = tokio::join!(
        send(&app, query(&previous, "project-a"), StatusCode::UNAUTHORIZED),
        async {
            let request = tokio::time::timeout(Duration::from_secs(5), requests.next())
                .await
                .unwrap()
                .unwrap();
            let inbox = request.reply.unwrap();
            assert!(inbox.as_str().starts_with(&format!("_INBOX.{tenant}.{first}.")));
            let current = login(&app, &issuer, &previous, "second.example").await;
            assert!(current != previous);
            assert!(authenticated(&previous).is_none());
            assert_eq!(authenticated(&current).as_ref(), Some(&second));
            let late = ListEligibleCredentialsResponse {
                credential_options: vec![],
                secret_refs: vec![first_ref.clone()],
            };
            client.publish(inbox, late.encode_to_vec().into()).await.unwrap();
            current
        }
    );
    let body = to_bytes(stale.into_body(), 1024).await.unwrap();
    assert!(!body.windows(first_ref.len()).any(|value| value == first_ref.as_bytes()));
    requests.unsubscribe().await.unwrap();
    send(&app, query(&previous, "project-a"), StatusCode::UNAUTHORIZED).await;
    check_directory(&current, "project-b", "project-a", &second_ref).await;
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep browser scenarios grouped under the OIDC browser-test directory"
    )
)]
#[path = "browser_tests/activation.rs"]
mod activation;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep browser scenarios grouped under the OIDC browser-test directory"
    )
)]
#[path = "browser_tests/api_token_tests.rs"]
mod api_token_tests;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep browser scenarios grouped under the OIDC browser-test directory"
    )
)]
#[path = "browser_tests/enrollment.rs"]
mod enrollment;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep browser scenarios grouped under the OIDC browser-test directory"
    )
)]
#[path = "browser_tests/oauth_tests.rs"]
mod oauth_tests;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep browser scenarios grouped under the OIDC browser-test directory"
    )
)]
#[path = "browser_tests/proxy_tests.rs"]
mod proxy_tests;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep browser scenarios grouped under the OIDC browser-test directory"
    )
)]
#[path = "browser_tests/registration_tests.rs"]
mod registration_tests;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep browser scenarios grouped under the OIDC browser-test directory"
    )
)]
#[path = "browser_tests/revocation_tests.rs"]
mod revocation_tests;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep browser scenarios grouped under the OIDC browser-test directory"
    )
)]
#[path = "browser_tests/session_tests.rs"]
mod session_tests;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep browser scenarios grouped under the OIDC browser-test directory"
    )
)]
#[path = "browser_tests/status_tests.rs"]
mod status_tests;

#[tokio::test]
async fn signed_in_bedrock_setup_filters_inventory_and_replays_through_revocation() {
    let BrowserFixture {
        _server,
        issuer,
        tenant,
        client,
        sessions,
        app,
        ..
    } = browser_fixture().await;
    let active = login(&app, &issuer, "other=1", "person.example").await;
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, active.parse().unwrap());
    let person = sessions.authenticate(&headers).unwrap();
    let inventory = inventory(&client).await;
    let reference = "A".repeat(43);
    let access = tempfile::NamedTempFile::new().unwrap();
    let grant = registration_tests::grant(&tenant, &person, BEDROCK);
    std::fs::write(access.path(), &grant).unwrap();
    let directory = credential_directory::serve(&client, access.path().to_owned())
        .await
        .unwrap();
    let lookup = |url: &str| {
        let mut request = query(&active, "project-a");
        *request.body_mut() = Body::from(
            ListEligibleCredentialsRequest {
                parent_node_id: "project-a".into(),
                provider_id: "bedrock".into(),
                base_url: url.into(),
            }
            .encode_to_vec(),
        );
        request
    };
    let read = async || {
        let reply = send(&app, lookup(BEDROCK.url), StatusCode::OK).await;
        let body = to_bytes(reply.into_body(), 1024).await.unwrap();
        ListEligibleCredentialsResponse::decode_from_slice(&body).unwrap()
    };
    send(&app, lookup(OPENAI.url), StatusCode::FORBIDDEN).await;
    let before = read().await;
    assert!(before.secret_refs.is_empty());
    assert_eq!(before.credential_options.len(), 1);
    let option = &before.credential_options[0];
    assert_eq!(option.display_name, "Production");
    assert_eq!(option.connection_id, "connection-1");
    assert_eq!(option.served_model, BEDROCK.model);
    assert!(option.secret_ref == reference);
    let publish = async |id: &str| {
        let credential = uuid::Uuid::new_v4().to_string();
        let entry: CustodyEntry = serde_json::from_value(json!({
            "tenant":tenant.as_str(), "secret_ref":id,"provider_id":"bedrock","parent_node_id":"project-a",
            "base_url":BEDROCK.url,"credential_owner":"project-a","credential_id":credential
        }))
        .unwrap();
        inventory.publish(entry).await.unwrap();
        credential
    };
    publish(&URL_SAFE_NO_PAD.encode([1u8; 32])).await;
    assert!(read().await.secret_refs.is_empty());
    let credential = publish(&reference).await;
    assert!(read().await.secret_refs == [reference]);
    std::fs::write(access.path(), grant.replace(person.id().as_str(), "another")).unwrap();
    send(&app, lookup(BEDROCK.url), StatusCode::FORBIDDEN).await;
    directory.stop().await.unwrap();
    status_tests::check_history(&app, &client, &active, &tenant, &person, &credential, BEDROCK).await;
}
