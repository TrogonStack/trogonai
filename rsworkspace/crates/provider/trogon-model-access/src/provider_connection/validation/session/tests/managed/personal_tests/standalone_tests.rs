use super::*;
use crate::provider_connection::session_rpc::{Caller, MessagesEndpoint};
use crate::test_gateway::{histories, selection};
use oauth::{GatewayAccount, GatewaySelection};
use rand_core::{OsRng, RngCore as _};
use tokio::net::TcpListener;
use trogon_connector_relay::RelayConfirmationKey;

use zeroize::Zeroizing;

fn setup() -> (Caller, RelayConfirmationKey, Arc<Fixture>) {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let protocol = PersonalProtocol::Messages;
    let mut seed = Zeroizing::new([0; 32]);
    OsRng.fill_bytes(seed.as_mut());
    let key = RelayConfirmationKey::from_seed(*seed).unwrap();
    let (connection, grant) = histories(&tenant, key.key_id(), protocol);
    let fixture = Arc::new(Fixture {
        connection,
        grant: std::sync::Mutex::new(grant),
        requests: AtomicUsize::new(0),
        counts: AtomicUsize::new(0),
        native: AtomicUsize::new(0),
        protocol,
    });
    let caller = Caller {
        tenant,
        person: SubjectPrincipal::from_tokens("person", "fixture").unwrap(),
    };
    (caller, key, fixture)
}

async fn install(
    caller: &Caller,
    key: RelayConfirmationKey,
    fixture: &Arc<Fixture>,
    selected: GatewaySelection,
) -> Result<GatewayAccount, SessionRouteError> {
    GatewayAccount::install(
        selected,
        caller,
        fixture.clone(),
        key,
        |origin, key, grant, binding, expiry| {
            OAuthRelay::with_transport(origin, key, grant, binding, expiry, Transport(fixture.clone()))
        },
    )
    .await
}

#[test]
fn standalone_responses_pin_does_not_relax_the_managed_session_model() {
    let protocol = PersonalProtocol::Responses;
    assert!(protocol.valid_native_model("gpt-6.3-astra"));
    assert!(!protocol.valid_model("gpt-6.3-astra"));
    for model in ["", "model name", "bad\nmodel", &"x".repeat(257)] {
        assert!(!protocol.valid_native_model(model));
    }
}

#[tokio::test]
async fn standalone_requires_the_exact_person_replica_key_revision_and_live_workload() {
    let (mut caller, key, fixture) = setup();
    for invalid in [
        GatewaySelection {
            protocol: PersonalProtocol::Responses,
            model: "gpt-6.3-astra".into(),
            ..selection()
        },
        GatewaySelection {
            revision: 8,
            ..selection()
        },
        GatewaySelection {
            tenant_node: "other".into(),
            ..selection()
        },
        GatewaySelection {
            spiffe_id: "spiffe://example.test/other".into(),
            ..selection()
        },
        GatewaySelection {
            project: "other".into(),
            ..selection()
        },
        GatewaySelection {
            relay_origin: "https://other.invalid".into(),
            ..selection()
        },
        GatewaySelection {
            grant: "other".into(),
            ..selection()
        },
    ] {
        assert!(install(&caller, key.clone(), &fixture, invalid).await.is_err());
    }
    let (_, wrong, _) = setup();
    assert!(install(&caller, wrong, &fixture, selection()).await.is_err());
    let account = install(&caller, key.clone(), &fixture, selection()).await.unwrap();
    caller.person = SubjectPrincipal::from_tokens("person", "other").unwrap();
    assert!(install(&caller, key, &fixture, selection()).await.is_err());
    assert!(account.selection(&caller).is_err());
    fixture
        .grant
        .lock()
        .unwrap()
        .terms
        .get_or_insert_default()
        .expires_at
        .get_or_insert_default()
        .seconds += 30;
    account.check().await.unwrap();
    fixture
        .grant
        .lock()
        .unwrap()
        .terms
        .get_or_insert_default()
        .authorization_generation += 1;
    assert!(account.check().await.is_err());
    assert_eq!(fixture.native.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn standalone_native_http_tools_follow_up_count_and_revocation_without_session() {
    let (caller, key, fixture) = setup();
    let account = install(&caller, key, &fixture, selection()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut bytes = Zeroizing::new([0; 32]);
    OsRng.fill_bytes(bytes.as_mut());
    let bearer = Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_slice()));
    let endpoint = MessagesEndpoint::new(
        listener,
        caller,
        Sha256::digest(bearer.as_bytes()).into(),
        Instant::now() + Duration::from_secs(30),
    )
    .unwrap();
    let task = tokio::spawn(endpoint.serve_standalone(account, std::future::pending()));
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let post = |path: &str, body: &'static str| {
        http.post(format!("http://{address}/v1/messages{path}?beta=true"))
            .header("content-type", "application/json")
            .header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", "feature-one")
            .body(body)
    };
    assert_eq!(post("", native::FIRST).send().await.unwrap().status(), 401);
    let authed = |path, body| post(path, body).bearer_auth(bearer.as_str());
    assert_eq!(
        authed("", native::FIRST)
            .header("x-trogon-project", "project")
            .header("x-trogon-connection", "personal")
            .header("x-trogon-revision", "6")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for (path, payload, expected, mime) in [
        ("", native::FIRST, native::TOOL, "text/event-stream"),
        ("", native::FOLLOW_UP, native::ANSWER, "application/json"),
        ("/count_tokens", native::COUNT, native::TOKENS, "application/json"),
    ] {
        let response = authed(path, payload).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], mime);
        assert_eq!(response.bytes().await.unwrap().as_ref(), expected.as_bytes());
    }
    fixture.grant.lock().unwrap().lifecycle = grants_v1::ConnectionGrantLifecycle::Revoked.into();
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert!(result.is_err());
    assert_eq!(fixture.native.load(Ordering::SeqCst), 3);
}
