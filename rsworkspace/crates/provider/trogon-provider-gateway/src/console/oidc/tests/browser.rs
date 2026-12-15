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
use trogon_nats::{Location, NKeySeed, NatsAuth, NatsConfig, NatsTls, test_support::TlsTestServer};
use trogon_provider_gateway::provider_connection::custody_inventory::{CustodyEntry, ProviderCustodyInventory};
use trogonai_proto::model_access::provider_management::v1alpha1::{
    ListEligibleCredentialsRequest, ListEligibleCredentialsResponse,
};

use super::*;
use crate::console::{Console, Relay, Sessions, public_origin, router};
use crate::credential_directory;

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
    let payload = ListEligibleCredentialsRequest {
        parent_node_id: project.to_owned(),
        provider_id: "openai".into(),
        base_url: "https://api.openai.com/v1".into(),
    };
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

async fn login(app: &Router, issuer: &Issuer) -> String {
    let login = send(app, post("/auth/login", "other=1"), StatusCode::SEE_OTHER).await;
    let location = Url::parse(login.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let params: std::collections::BTreeMap<_, _> = location.query_pairs().collect();
    let (jwt, jwks, _) = signed_login(&issuer.issuer, &params["nonce"]);
    let code = KeyPair::new_user().public_key();
    let callback = || {
        Request::get(format!("/auth/callback?code={code}&state={}", params["state"]))
            .header(header::COOKIE, cookie(&login))
            .body(Body::empty())
            .unwrap()
    };
    let (active, body) = tokio::join!(send(app, callback(), StatusCode::SEE_OTHER), async {
        let form = issuer
            .respond("POST /oidc/token", "200 OK", json!({"id_token":jwt}))
            .await;
        issuer.respond("GET /oidc/jwks", "200 OK", jwks).await;
        form
    });
    let form: std::collections::BTreeMap<_, _> = url::form_urlencoded::parse(&body).collect();
    assert!(form["code"] == code.as_str());
    assert!(URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())) == params["code_challenge"]);
    assert_eq!(active.headers()[header::LOCATION], "/provider-settings");
    assert!(cookie(&active) != cookie(&login));
    send(app, callback(), StatusCode::UNAUTHORIZED).await;
    cookie(&active).to_owned()
}

async fn inventory(client: &async_nats::Client, tenant: &TenantAccount, reference: &str) -> String {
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
    let inventory = ProviderCustodyInventory::open(&js).await.unwrap();
    let credential = uuid::Uuid::new_v4().to_string();
    let entry: CustodyEntry = serde_json::from_value(json!({
        "tenant":tenant.as_str(),"secret_ref":reference,"provider_id":"openai","parent_node_id":"project-a",
        "base_url":"https://api.openai.com/v1","credential_owner":"project-a","credential_id":credential
    }))
    .unwrap();
    inventory.publish(entry).await.unwrap();
    credential
}

#[tokio::test]
async fn signed_in_browser_reads_authorized_custody_handles_and_logout_cancels_pending_replies() {
    let issuer = Issuer::new().await;
    let tenant = tenant();
    let oidc = issuer.discover(issuer.metadata(), &tenant).await.unwrap();
    let operator = KeyPair::new_user();
    let relay = KeyPair::new_user();
    let subject = format!("{tenant}.model_access.v1.person.*.ProviderCredentialService.ListEligibleCredentials");
    let enrollment = format!("{tenant}.model_access.v1.person.*.ProviderEnrollmentService.EnrollApprovedCredential");
    let status = format!("{tenant}.model_access.v1.person.*.ProviderConnectionStatusService.GetConnectionStatus");
    let register = format!("{tenant}.model_access.v1.person.*.ProviderRegistrationService.RegisterConnection");
    let validate = format!("{tenant}.model_access.v1.person.*.ProviderValidationService.ValidateConnection");
    let activate = format!("{tenant}.model_access.v1.person.*.ProviderActivationService.ActivateConnection");
    let revoke = format!("{tenant}.model_access.v1.person.*.ProviderRevocationService.RevokeConnection");
    let users = json!([
        {"nkey":operator.public_key()},
        {"nkey":relay.public_key(), "permissions":{"publish":[subject,enrollment,status,register,validate,activate,revoke],"subscribe":[format!("_INBOX.{tenant}.person.*.>")]}}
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
    let client = crate::model_request::connect_operator(&config(&operator))
        .await
        .unwrap();
    let reference = "A".repeat(43);
    let credential = inventory(&client, &tenant, &reference).await;
    let sessions = Sessions::default();
    let app = router(
        Console {
            origin: public_origin(CONSOLE).unwrap(),
            oidc,
            sessions: sessions.clone(),
        },
        Relay {
            tenant: tenant.clone(),
            nats: config(&relay),
        },
    );
    let mut foreign = post("/auth/login", "other=1");
    foreign.headers_mut().remove(header::ORIGIN);
    send(&app, foreign, StatusCode::FORBIDDEN).await;
    send(&app, query("other=1", "project-a"), StatusCode::UNAUTHORIZED).await;
    let active = login(&app, &issuer).await;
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
    status::check_history(&app, &client, &active, &tenant, &person, &credential).await;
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

mod activation;
mod enrollment;
mod registration;
mod revocation;
mod status;
