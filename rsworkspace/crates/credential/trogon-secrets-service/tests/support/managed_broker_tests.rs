use async_nats::{HeaderMap, RequestErrorKind};
use buffa::Message as _;
use grpc_nats_micro::{ContentType, constants::HEADER_CONTENT_TYPE, status_codec::decode_reply};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialResponse, CredentialReply, ReplaceRejectedAccess, acquire_credential_response, credential_reply,
};

use super::*;

#[test]
fn broker_admits_only_the_grants_bound_to_its_provider() {
    let prompt = acquire_request("prompt");
    let models = request_for_grant("catalog", MODELS);
    let key = request_for_grant("verify", OPENROUTER_KEY);
    let chat = GrantPins::new(FixtureTarget::ChatGpt, None);
    let router = GrantPins::new(FixtureTarget::OpenRouter, None);
    assert_eq!(chat.admit(&prompt).unwrap(), GRANT);
    assert_eq!(chat.admit(&models).unwrap(), MODELS);
    assert!(chat.admit(&key).is_err());
    assert_eq!(FixtureTarget::ChatGpt.host(), "api.openai.com");
    assert_eq!(router.admit(&key).unwrap(), OPENROUTER_KEY);
    assert!(router.admit(&prompt).is_err());
    assert!(router.admit(&models).is_err());
    assert_eq!(FixtureTarget::OpenRouter.host(), "openrouter.ai");
}

#[test]
fn replacement_needs_one_exact_local_authorization() {
    let pins = GrantPins::new(FixtureTarget::ChatGpt, None);
    let mut request = request_for_grant("read-again", MODELS);
    let mut replacement = ReplaceRejectedAccess {
        rejected_credential_generation: 3,
        ..Default::default()
    };
    let original = replacement.original_acquisition_ref.get_or_insert_default();
    original.tenant_id = tenant_node().into();
    original.resource_parent = project().into();
    original.acquisition_id.get_or_insert_default().sha256 = vec![1; 32];
    let id = request.invocation_id.as_option().unwrap().clone();
    let initial = request.clone();
    request.purpose.get_or_insert_default().purpose =
        Some(acquisition_purpose::Purpose::Replacement(Box::new(replacement.clone())));
    assert!(pins.admit(&request).is_err(), "unverified replacement must be refused");
    assert!(pins.reserve_read(GRANT, id.clone(), replacement.clone()).is_err());
    pins.reserve_read(MODELS, id, replacement).unwrap();
    assert!(pins.admit(&initial).is_err());
    let mut wrong_grant = request_for_grant("read-again", GRANT);
    wrong_grant.purpose = request.purpose.clone();
    assert!(pins.admit(&wrong_grant).is_err());
    let mut wrong_invocation = request.clone();
    wrong_invocation.invocation_id.get_or_insert_default().value.push('x');
    assert!(pins.admit(&wrong_invocation).is_err());
    for change_generation in [true, false] {
        let mut wrong = request.clone();
        let Some(acquisition_purpose::Purpose::Replacement(value)) = &mut wrong.purpose.get_or_insert_default().purpose
        else {
            unreachable!()
        };
        if change_generation {
            value.rejected_credential_generation += 1;
        } else {
            value
                .original_acquisition_ref
                .get_or_insert_default()
                .acquisition_id
                .get_or_insert_default()
                .sha256 = vec![2; 32];
        }
        assert!(pins.admit(&wrong).is_err());
    }
    let mut prepared = initial;
    pins.prepare_read(&mut prepared);
    assert_eq!(prepared, request);
    assert_eq!(pins.admit(&request).unwrap(), MODELS);
    assert!(pins.admit(&request).is_err(), "replacement was already consumed");
}

#[test]
fn durable_grants_require_the_current_route_and_executor_lifetime() {
    let boot = uuid::Uuid::new_v4().to_string();
    let pins = GrantPins::new(FixtureTarget::ChatGpt, Some(boot.clone()));
    let id = format!("models-{boot}");
    let current = request_for_grant("catalog", &id);
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!(pins.admit(&current).is_err());
    assert!(pins.activate(MODELS, &id, now - 1).is_err());
    assert!(pins.activate(MODELS, MODELS, now + 60).is_err());
    assert!(pins.activate(GRANT, &id, now + 60).is_err());
    assert!(pins.activate(OPENROUTER_KEY, &format!("key-{boot}"), now + 60).is_err());
    pins.activate(MODELS, &id, now + 60).unwrap();
    assert_eq!(pins.admit(&current).unwrap(), id);
    for denied in [
        request_for_grant("catalog", "models-prior"),
        request_for_grant("catalog", MODELS),
        request_for_grant("catalog", &format!("key-{boot}")),
        request_for_grant("catalog", &format!("grant-{boot}")),
    ] {
        assert!(pins.admit(&denied).is_err());
    }
    let next = format!("models-{}", uuid::Uuid::new_v4());
    pins.activate(MODELS, &next, now + 60).unwrap();
    assert!(pins.admit(&current).is_err());
    assert_eq!(pins.admit(&request_for_grant("catalog", &next)).unwrap(), next);
    pins.clear().unwrap();
    assert!(pins.admit(&request_for_grant("catalog", &next)).is_err());
}

#[test]
fn plan_enrollment_uses_the_same_scope_order_as_custody_refresh() {
    let grant = Grant {
        registration: Registration {
            client_id: "registered".into(),
            subject_hash: "a".repeat(43),
        },
        access: SecretString::new(uuid::Uuid::new_v4().to_string()).unwrap(),
        refresh: SecretString::new(uuid::Uuid::new_v4().to_string()).unwrap(),
        expires_at: 100,
        earliest_refresh_at: None,
        scopes: vec!["profile".into(), "email".into(), "profile".into()],
    };
    assert_eq!(
        plan_token(grant).granted_scope,
        Some(vec!["email".to_owned(), "profile".to_owned()])
    );
}

#[test]
fn durable_custody_pins_registration_and_isolates_provider_and_connection() {
    let registration = Registration {
        client_id: "registered".into(),
        subject_hash: "a".repeat(43),
    };
    let original = custody_owner("tenant", Some(&registration)).unwrap();
    assert_eq!(original, custody_owner("tenant", Some(&registration)).unwrap());
    assert_ne!(original, custody_owner("other", Some(&registration)).unwrap());
    assert_ne!(original, custody_owner("tenant", None).unwrap());
    let changed = Registration {
        subject_hash: "b".repeat(43),
        ..registration.clone()
    };
    assert_ne!(original, custody_owner("tenant", Some(&changed)).unwrap());
    let changed = Registration {
        client_id: "another".into(),
        ..registration
    };
    assert_ne!(original, custody_owner("tenant", Some(&changed)).unwrap());
    let secret = durable_secret_ref("first");
    assert_eq!(secret.len(), 43);
    assert_eq!(secret, durable_secret_ref("first"));
    assert_ne!(secret, durable_secret_ref("second"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_program_that_needs_the_callers_environment_is_not_openbao() {
    // A shell writes each script: a write handle in this process could leak into a concurrent fork
    // and make the script too busy to run.
    let install = |script: &'static str| async move {
        let dir = tempfile::tempdir().unwrap();
        let written = Command::new("/bin/sh")
            .args(["-c", r#"printf '%s' "$1" > bao && chmod 700 bao"#, "sh", script])
            .current_dir(dir.path())
            .status()
            .await
            .unwrap();
        assert!(written.success());
        dir
    };
    let shim = install("#!/bin/sh\n[ -n \"$HOME\" ]\n").await;
    let real = install("#!/bin/sh\nexit 0\n").await;
    let empty = tempfile::tempdir().unwrap();
    let search = |dirs: &[&TempDir]| std::env::join_paths(dirs.iter().map(|dir| dir.path())).unwrap();

    let found = openbao_program(&search(&[&empty, &shim, &real]), empty.path()).await;
    assert_eq!(found, Some(real.path().join("bao")));
    let found = openbao_program(&search(&[&empty, &shim]), empty.path()).await;
    assert_eq!(found, None);
}

#[tokio::test]
#[ignore = "requires local OpenBao and Docker for isolated JetStream"]
async fn owner_removal_never_needs_an_executor_or_a_decryption_grant() {
    trogon_std::tls::install_default_crypto_provider();
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let (mut process, _storage, bao) = local_openbao().await;
    let history = CredentialHistoryStore::open(js.clone(), CredentialHistoryStoreConfig::new(parent()))
        .await
        .unwrap();
    let tenant = KeyPair::new_account().public_key();
    let connection = "enrolled";
    let secret = SecretRef {
        id: durable_secret_ref(connection),
    };
    let initial = token_set_ref(custody_owner(&tenant, None).unwrap(), &secret, 1);
    let restore = JetStreamTestServer::start().await;
    let inputs = DurableInputs {
        broker: server.client().await,
        executor: server.client().await,
        restore: restore.client().await,
        address: bao.address.clone(),
        admin: bao.admin.clone(),
    };
    let key = SecretString::new(uuid::Uuid::new_v4().to_string()).unwrap();
    let fixture = Box::pin(NativeBrokerFixture::durable(
        inputs,
        &tenant,
        connection,
        ChatGpt::production().unwrap(),
        DurableAuth::OpenRouter(Some(key)),
        &uuid::Uuid::new_v4().to_string(),
    ))
    .await
    .unwrap();
    fixture.suspend().await;
    let executors = || js.get_stream("BROKER_TEST_EXECUTORS");
    let issued = executors().await.unwrap().cached_info().state.last_sequence;
    assert!(
        remove_from_store(js.clone(), &bao, "another", connection, None)
            .await
            .is_err()
    );
    assert!(
        remove_from_store(js.clone(), &bao, &tenant, "another", None)
            .await
            .is_err()
    );
    assert!(history.admit_refresh(&secret).await.is_ok());
    remove_from_store(js.clone(), &bao, &tenant, connection, None)
        .await
        .unwrap();
    assert!(history.admit_refresh(&secret).await.is_err());
    remove_from_store(js.clone(), &bao, &tenant, connection, None)
        .await
        .unwrap();
    assert_eq!(executors().await.unwrap().cached_info().state.last_sequence, issued);
    let path = bao.store.token_set_metadata_path(initial.locator());
    let metadata: serde_json::Value = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{}/v1/{path}", bao.address))
        .header("X-Vault-Token", bao.admin.as_str())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(metadata["data"]["versions"]["1"]["destroyed"], true);
    process.kill().await.unwrap();
}

#[tokio::test]
#[ignore = "requires local OpenBao and Docker for isolated JetStream"]
async fn openrouter_key_reopens_from_custody_and_disconnect_removes_storage() {
    let tenant = KeyPair::new_account().public_key();
    let connection = "C".repeat(43);
    let key = SecretString::new(uuid::Uuid::new_v4().to_string()).unwrap();
    let mut servers = Vec::new();
    let mut fixture = Box::pin(NativeBrokerFixture::start_openrouter(
        &mut servers,
        &tenant,
        &connection,
        key.clone(),
    ))
    .await;
    let storage = fixture.isolated.as_ref().unwrap().1.path().to_owned();
    assert!(storage.join("data").read_dir().unwrap().next().is_some());
    #[cfg(unix)]
    {
        assert_eq!(storage.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    }
    let subject = format!("{tenant}.secrets-broker.v1.service.{SERVICE}.CredentialBrokerService.AcquireCredential");
    let executor = fixture.executor();
    for invocation in ["initial", "reopened"] {
        if invocation == "reopened" {
            fixture.restart().await;
        }
        let mut headers = HeaderMap::new();
        headers.insert(HEADER_CONTENT_TYPE, ContentType::Protobuf.header_value());
        let request = request_for_grant(invocation, OPENROUTER_KEY);
        let payload = bytes::Bytes::from(request.encode_to_vec());
        let response = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match executor
                    .request_with_headers(subject.clone(), headers.clone(), payload.clone())
                    .await
                {
                    Err(e) if e.kind() == RequestErrorKind::NoResponders => {
                        tokio::time::sleep(Duration::from_millis(10)).await
                    }
                    reply => break reply.expect("broker acquisition"),
                }
            }
        })
        .await
        .unwrap();
        let reply: AcquireCredentialResponse =
            decode_reply(response.headers.as_ref(), &response.payload, ContentType::Protobuf).expect("broker reply");
        let sealed = reply
            .result
            .and_then(|result| match result {
                acquire_credential_response::Result::Credential(reply) => Some(reply),
                _ => None,
            })
            .expect("sealed key");
        let plaintext = Zeroizing::new(
            fixture
                .reply_key()
                .open(&sealed.xkey_sealed_reply, &fixture.broker.service_xkey)
                .unwrap(),
        );
        let reply = CredentialReply::decode_from_slice(&plaintext).unwrap();
        assert!(
            matches!(reply.credential, Some(credential_reply::Credential::AccessCredential(material)) if material == key.as_str().as_bytes())
        );
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let until = reply.access_metadata.valid_until.seconds;
        assert!(until > now && until <= now + 3600);
        assert_eq!(fixture.generation().await, 1);
    }
    fixture.stop().await;
    assert!(!storage.exists());
}
