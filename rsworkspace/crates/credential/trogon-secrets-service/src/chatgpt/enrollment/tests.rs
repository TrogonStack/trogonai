use std::collections::BTreeMap;

use trogon_nats::test_support::JetStreamTestServer;

use super::*;

fn scope() -> AccountScope<'static> {
    AccountScope {
        organization: "business",
        environment: "local",
        tenant: "tenant",
        project: "project",
        owner: "owner",
        slot: "default",
    }
}

fn account(store: &kv::Store, scope: AccountScope<'_>) -> Account {
    account_with_provider(store, scope, ChatGpt::loopback(12345).unwrap())
}

fn account_with_provider(store: &kv::Store, scope: AccountScope<'_>, provider: ChatGpt) -> Account {
    let host = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, b"test.example");
    Account::new(
        store.clone(),
        scope,
        provider,
        host.urn().to_string(),
        "Local Console".into(),
        "https://localhost:8443".into(),
    )
    .unwrap()
}

async fn store(server: &JetStreamTestServer) -> kv::Store {
    server
        .jetstream()
        .await
        .create_key_value(kv::Config {
            bucket: "TEST_CHATGPT_REGISTRATION".into(),
            ..Default::default()
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn reopens_scoped_registration_without_replacing_a_different_account() {
    let server = JetStreamTestServer::start().await;
    let store = store(&server).await;
    let first = account(&store, scope());
    let registration = Registration {
        client_id: "application".into(),
        subject_hash: random().unwrap(),
    };
    first.pin(&registration).await.unwrap();
    drop(first);
    let restored = account(&store, scope());
    assert!(restored.registration().await.unwrap().as_ref() == Some(&registration));
    restored.pin(&registration).await.unwrap();
    let same_client = Registration {
        client_id: registration.client_id.clone(),
        subject_hash: random().unwrap(),
    };
    assert!(matches!(restored.pin(&same_client).await, Err(Error::AccountMismatch)));
    let location = restored.begin([1; 32], Intent::Reconnect).await.unwrap();
    let url = Url::parse(&location).unwrap();
    let params: BTreeMap<_, _> = url.query_pairs().collect();
    assert!(params["client_id"] == registration.client_id && !params.contains_key("agent_name_hint"));
    for other in [
        AccountScope {
            organization: "other",
            ..scope()
        },
        AccountScope {
            environment: "production",
            ..scope()
        },
        AccountScope {
            tenant: "other",
            ..scope()
        },
        AccountScope {
            project: "other",
            ..scope()
        },
        AccountScope {
            owner: "other",
            ..scope()
        },
        AccountScope {
            slot: "work",
            ..scope()
        },
    ] {
        assert!(account(&store, other).registration().await.unwrap().is_none());
    }
}

#[tokio::test]
async fn duplicate_consent_and_stale_browser_receipt_cannot_consume_a_denial() {
    let server = JetStreamTestServer::start().await;
    let store = store(&server).await;
    let account = account(&store, scope());
    let binding = [1; 32];
    let stale = [2; 32];
    let start = account.begin(binding, Intent::Register).await.unwrap();
    assert!(matches!(
        account.begin(stale, Intent::Register).await,
        Err(Error::Callback)
    ));
    let auth = Url::parse(&start).unwrap();
    let params: BTreeMap<_, _> = auth.query_pairs().collect();
    let redirect = &params["redirect_uri"];
    let http = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let invalid = format!("{redirect}?state=stale&error=access_denied");
    assert_eq!(
        http.get(invalid).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let denied = format!("{redirect}?state={}&error=access_denied", params["state"]);
    let response = http.get(&denied).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
    let returned = Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    assert!(
        returned
            .as_str()
            .starts_with("https://localhost:8443/auth/provider/callback?receipt=")
    );
    let values: BTreeMap<_, _> = returned.query_pairs().collect();
    assert_eq!(values.len(), 1);
    let receipt = &values["receipt"];
    assert_eq!(
        http.get(&denied).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert!(matches!(account.finish(stale, receipt).await, Err(Error::Callback)));
    assert!(matches!(account.finish(binding, "stale").await, Err(Error::Callback)));
    assert!(matches!(account.finish(binding, receipt).await, Err(Error::Denied)));
    assert!(matches!(account.finish(binding, receipt).await, Err(Error::Callback)));
    assert!(account.registration().await.unwrap().is_none());
    assert!(account.begin(stale, Intent::Register).await.is_ok());
}

#[tokio::test]
async fn workspace_refusal_reaches_the_bound_console_without_changing_registration() {
    let server = JetStreamTestServer::start().await;
    let store = store(&server).await;
    let account = account(&store, scope());
    let registration = Registration {
        client_id: "issued".into(),
        subject_hash: random().unwrap(),
    };
    account.pin(&registration).await.unwrap();
    let before = store.entry(&account.key).await.unwrap().unwrap().revision;
    let binding = [1; 32];
    let location = account.begin(binding, Intent::Reconnect).await.unwrap();
    let auth = Url::parse(&location).unwrap();
    let params: BTreeMap<_, _> = auth.query_pairs().collect();
    let redirect = &params["redirect_uri"];
    let http = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let capture = Capture::default();
    let _guard = capture.install();
    for field in ["code", "error"] {
        let invalid = format!("{redirect}?state={}&client_id=wrong-client&{field}=", params["state"]);
        let response = http.get(invalid).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let log = capture.contents();
    assert!(log.contains("invalid_callback"));
    assert!(!log.contains("wrong-client") && !log.contains(params["state"].as_ref()));
    let callback = format!(
        "{redirect}?state={}&error=3p_login_workspace_scope_denied&error_description=private",
        params["state"]
    );
    let response = http.get(callback).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response.headers()[header::LOCATION].to_str().unwrap();
    assert!(!location.contains("private") && !location.contains("denied"));
    let returned = Url::parse(location).unwrap();
    let values: BTreeMap<_, _> = returned.query_pairs().collect();
    assert_eq!(values.len(), 1);
    assert!(matches!(
        account.finish(binding, &values["receipt"]).await,
        Err(Error::WorkspaceScopeDenied)
    ));
    assert!(account.registration().await.unwrap().as_ref() == Some(&registration));
    assert_eq!(store.entry(&account.key).await.unwrap().unwrap().revision, before);
}

#[tokio::test]
async fn enrollment_requires_an_explicit_intent_matching_the_saved_registration() {
    let server = JetStreamTestServer::start().await;
    let store = store(&server).await;
    let account = account(&store, scope());
    let binding = [1; 32];
    assert!(matches!(
        account.begin(binding, Intent::Reconnect).await,
        Err(Error::RegistrationRequired)
    ));
    assert!(account.registration().await.unwrap().is_none());
    let registration = Registration {
        client_id: "application".into(),
        subject_hash: random().unwrap(),
    };
    account.pin(&registration).await.unwrap();
    assert!(matches!(
        account.begin(binding, Intent::Register).await,
        Err(Error::AlreadyRegistered)
    ));
    let location = account.begin(binding, Intent::Reconnect).await.unwrap();
    assert!(!location.contains("dynamic_agent_client") && !location.contains("agent_name_hint"));
}

async fn receipt(location: &str, result: &str) -> String {
    let auth = Url::parse(location).unwrap();
    let params: BTreeMap<_, _> = auth.query_pairs().collect();
    let http = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let callback = format!("{}?state={}&{result}", params["redirect_uri"], params["state"]);
    let response = http.get(callback).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let returned = Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let values: BTreeMap<_, _> = returned.query_pairs().collect();
    assert_eq!(values.len(), 1);
    values["receipt"].to_string()
}

#[derive(Clone, Default)]
struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl Capture {
    fn install(&self) -> tracing::subscriber::DefaultGuard {
        let writer = self.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_env_filter("trogon_secrets_service::chatgpt=info")
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::set_default(subscriber)
    }
    fn contents(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn refusal_and_client_change_are_bound_to_the_browser_and_only_trace_categories() {
    let server = JetStreamTestServer::start().await;
    let store = store(&server).await;
    let account = account(&store, scope());
    let registration = Registration {
        client_id: "saved-application".into(),
        subject_hash: random().unwrap(),
    };
    account.pin(&registration).await.unwrap();
    let binding = [5; 32];
    let capture = Capture::default();
    let _guard = capture.install();
    let mut sensitive = vec![
        registration.client_id.clone(),
        registration.subject_hash.clone(),
        account.host_id.clone(),
        account.key.clone(),
    ];
    for (query, expected) in [
        ("error=access_denied&error_description=private-reason", Error::Denied),
        (
            "error=access_denied&error_code=3p_login_workspace_scope_denied",
            Error::WorkspaceScopeDenied,
        ),
        (
            "error=private-provider-code&error_description=private-reason",
            Error::ProviderRejected,
        ),
        (
            "iss=http%3A%2F%2F127.0.0.1%3A12345&client_id=foreign-client&code=private-code",
            Error::ClientMismatch,
        ),
        ("client_id=foreign-client&error=access_denied", Error::ClientMismatch),
    ] {
        let location = account.begin(binding, Intent::Reconnect).await.unwrap();
        let url = Url::parse(&location).unwrap();
        sensitive.extend(
            url.query_pairs()
                .filter(|(name, _)| matches!(name.as_ref(), "nonce" | "state" | "code_challenge" | "redirect_uri"))
                .map(|(_, value)| value.into_owned()),
        );
        let receipt = receipt(&location, query).await;
        assert!(matches!(account.finish([2; 32], &receipt).await, Err(Error::Callback)));
        let error = account.finish(binding, &receipt).await.err().unwrap();
        assert_eq!(error, expected);
        assert!(account.registration().await.unwrap().as_ref() == Some(&registration));
        sensitive.push(receipt);
    }
    let log = capture.contents();
    for category in [
        "invalid_callback",
        "access_denied",
        "workspace_scope_denied",
        "provider_rejected",
        "client_mismatch",
    ] {
        assert!(log.contains(category));
    }
    for private in [
        "private-reason",
        "private-provider-code",
        "private-code",
        "foreign-client",
        "3p_login_workspace_scope_denied",
        "http://",
        "https://",
        "receipt=",
    ] {
        assert!(!log.contains(private));
    }
    assert!(sensitive.iter().all(|value| !log.contains(value)));
}

#[tokio::test]
async fn absent_or_late_callback_times_out_without_replacing_the_registration() {
    let server = JetStreamTestServer::start().await;
    let store = store(&server).await;
    let account = account(&store, scope());
    let registration = Registration {
        client_id: "saved".into(),
        subject_hash: random().unwrap(),
    };
    account.pin(&registration).await.unwrap();
    let binding = [1; 32];
    let capture = Capture::default();
    let _guard = capture.install();
    let location = account.begin(binding, Intent::Reconnect).await.unwrap();
    assert!(!account.expire(binding).await);
    let url = Url::parse(&location).unwrap();
    let params: BTreeMap<_, _> = url.query_pairs().collect();
    let redirect = format!(
        "{}?state={}&error=access_denied",
        params["redirect_uri"], params["state"]
    );
    tokio::time::pause();
    tokio::time::advance(ATTEMPT_TTL).await;
    tokio::time::resume();
    assert!(!account.expire([2; 32]).await);
    assert!(account.expire(binding).await);
    assert!(!account.expire(binding).await);
    let http = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let late = http.get(redirect).send().await;
    assert!(late.is_err() || late.unwrap().status() == StatusCode::BAD_REQUEST);
    let log = capture.contents();
    assert!(log.contains("timeout") && !log.contains("denied") && !log.contains(params["state"].as_ref()));
    let location = account.begin(binding, Intent::Reconnect).await.unwrap();
    let receipt = receipt(&location, "error=access_denied").await;
    tokio::time::pause();
    tokio::time::advance(ATTEMPT_TTL).await;
    tokio::time::resume();
    assert!(matches!(account.finish(binding, &receipt).await, Err(Error::Timeout)));
    assert!(account.registration().await.unwrap().as_ref() == Some(&registration));
}

#[tokio::test]
async fn registration_changes_during_consent_stop_before_exchange() {
    use crate::chatgpt::tests::{CLIENT, Issuer};

    let server = JetStreamTestServer::start().await;
    let store = store(&server).await;
    let issuer = Issuer::new().await;
    let account = account_with_provider(&store, scope(), issuer.client.clone());
    let binding = [1; 32];
    for (intent, expected) in [
        (Intent::Register, Error::AlreadyRegistered),
        (Intent::Reconnect, Error::AccountMismatch),
    ] {
        let location = account.begin(binding, intent).await.unwrap();
        let replacement = Registration {
            client_id: CLIENT.into(),
            subject_hash: random().unwrap(),
        };
        let revision = store
            .put(&account.key, serde_json::to_vec(&replacement).unwrap().into())
            .await
            .unwrap();
        let receipt = receipt(&location, &format!("client_id={CLIENT}&code={}", random().unwrap())).await;
        let result = account.finish(binding, &receipt).await;
        assert_eq!(issuer.request_count(), 0);
        assert_eq!(result.err(), Some(expected));
        assert!(matches!(account.finish(binding, &receipt).await, Err(Error::Callback)));
        assert!(account.registration().await.unwrap().as_ref() == Some(&replacement));
        assert_eq!(store.entry(&account.key).await.unwrap().unwrap().revision, revision);
    }
}

#[tokio::test]
async fn signed_reauthorization_for_a_different_subject_preserves_the_original_pin() {
    use crate::chatgpt::tests::{CLIENT, Issuer, signed};
    use serde_json::json;

    let server = JetStreamTestServer::start().await;
    let store = store(&server).await;
    let issuer = Issuer::new().await;
    let account = account_with_provider(&store, scope(), issuer.client.clone());
    let subject = serde_json::to_vec(&[issuer.client.issuer.as_str(), CLIENT, "original-account"]).unwrap();
    let registration = Registration {
        client_id: CLIENT.into(),
        subject_hash: URL_SAFE_NO_PAD.encode(Sha256::digest(subject)),
    };
    account.pin(&registration).await.unwrap();
    let before = store.entry(&account.key).await.unwrap().unwrap().revision;
    let capture = Capture::default();
    let _guard = capture.install();
    let binding = [1; 32];
    let location = account.begin(binding, Intent::Reconnect).await.unwrap();
    let auth = Url::parse(&location).unwrap();
    let params: BTreeMap<_, _> = auth.query_pairs().collect();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let token = signed(
        &json!({"iss":issuer.client.issuer,"aud":CLIENT,"sub":"other-account","nonce":params["nonce"],"iat":now,"exp":now+600}),
    );
    let access = random().unwrap();
    let refresh = random().unwrap();
    issuer.respond(json!({"id_token":token,"token_type":"Bearer","scope":SCOPE,"access_token":access,"refresh_token":refresh,"expires_in":600}));
    let code = random().unwrap();
    let receipt = receipt(&location, &format!("client_id={CLIENT}&code={code}")).await;
    assert!(matches!(
        account.finish(binding, &receipt).await,
        Err(Error::AccountMismatch)
    ));
    assert!(matches!(account.finish(binding, &receipt).await, Err(Error::Callback)));
    assert!(account.registration().await.unwrap().as_ref() == Some(&registration));
    assert_eq!(store.entry(&account.key).await.unwrap().unwrap().revision, before);
    let log = capture.contents();
    assert!(log.contains("account_mismatch"));
    for value in [
        CLIENT,
        &token,
        &access,
        &refresh,
        &code,
        &receipt,
        &registration.subject_hash,
        "original-account",
        "other-account",
    ] {
        assert!(!log.contains(value));
    }
}
