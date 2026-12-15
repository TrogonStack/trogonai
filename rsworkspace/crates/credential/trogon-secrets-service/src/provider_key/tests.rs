use std::num::NonZeroU16;

use async_nats::jetstream;
use nkeys::{KeyPair, XKey};
use trogon_credential_aggregate::{CREDENTIAL_STREAM, credential_event_subject, releasable_version};
use trogon_credential_domain::{
    AuditCorrelationId, CredentialOwnerId, CredentialVersion, InjectionLocation, ReleaseHost, RuntimeServiceId,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secret_store::{InMemorySecretStore, SecretStorePut};
use trogon_std::time::SystemClock;

use super::*;
use crate::fixtures::{OWNER, tenant};
use crate::release_policies_file_wire::ReleasePoliciesFileWire;
use crate::release_request::StaticVersionRequirement;
use crate::{
    CredentialRelease, CredentialStateRead, JetStreamCredentialStates, RecordingReleaseAudit, ReleaseDestination,
    ReleaseRequest, TenantAccount, XkeySealer,
};

fn proposed(tenant: &TenantAccount) -> String {
    Plan::generate(tenant.as_str(), OWNER, ProviderEndpoint::OpenAi).unwrap()
}

fn parse(plan: &str) -> Plan {
    serde_json::from_str(plan).unwrap()
}

fn policies(document: &str) -> StaticReleasePolicies {
    let wire: ReleasePoliciesFileWire = toml::from_str(document).unwrap();
    let (key, policy) = wire.policies.into_iter().next().unwrap().into_policy().unwrap();
    StaticReleasePolicies::new().with_policy(key, policy)
}

fn owners(tenant: &TenantAccount) -> StaticTenantOwners {
    StaticTenantOwners::new().with_owner(tenant.clone(), CredentialOwnerId::new(OWNER).unwrap())
}

#[test]
fn only_the_reviewed_plan_and_exact_openai_release_scope_are_accepted() {
    let account = tenant();
    let plan = proposed(&account);
    let document = parse(&plan).policy_document().unwrap();
    let policy = policies(&document);
    let held = owners(&account);
    assert!(matches!(
        parse(&plan).authorize(&owners(&tenant()), &policy),
        Err(Error::Denied)
    ));
    assert!(matches!(
        parse(&proposed(&account)).authorize(&held, &policy),
        Err(Error::Denied)
    ));
    let transferred = tenant();
    let changed = plan.replace(account.as_str(), transferred.as_str());
    assert!(matches!(
        parse(&changed).authorize(&owners(&transferred), &policy),
        Err(Error::Denied)
    ));
    for expanded in [
        document.replace("\"api.openai.com\"", "\"api.openai.com\", \"other.example\""),
        document.replace("\"model-access\"", "\"model-access\", \"other-service\""),
        document.replace("\"authorization\"", "\"authorization\", \"other-header\""),
        document.replace(", \"model-validator\"", ""),
    ] {
        assert!(matches!(
            parse(&plan).authorize(&held, &policies(&expanded)),
            Err(Error::Denied)
        ));
    }
    let shorter = policies(&format!("{document}\ncache_ttl_secs = 10"));
    assert!(parse(&plan).authorize(&held, &shorter).is_ok());
}

#[test]
fn plans_without_an_endpoint_keep_the_legacy_openai_slot() {
    let mut legacy: serde_json::Value = serde_json::from_str(&proposed(&tenant())).unwrap();
    let openai = parse(&legacy.to_string()).identity().unwrap();
    legacy.as_object_mut().unwrap().remove("endpoint");
    assert_eq!(parse(&legacy.to_string()).identity().unwrap(), openai);
    assert_eq!(openai.1.source(), trogon_credential_domain::SourceKind::OpenAi);
}

#[tokio::test]
async fn cli_plans_bind_bedrock_keys_to_the_reviewed_regional_host() {
    use clap::Parser;
    use trogon_credential_domain::SourceKind;

    let account = tenant();
    let held = owners(&account);
    let args = [
        "trogon-secrets-service",
        "provider-key",
        "plan",
        "--tenant",
        account.as_str(),
        "--project",
        OWNER,
    ];
    for invalid in ["bedrock", "bedrock-us-west-2"] {
        assert!(ServiceArgs::try_parse_from(args.into_iter().chain(["--endpoint", invalid])).is_err());
    }
    let endpoint = "bedrock-us-east-1";
    let host = "bedrock-runtime.us-east-1.amazonaws.com";
    let cli = ServiceArgs::try_parse_from(args.into_iter().chain(["--endpoint", endpoint])).unwrap();
    let Some(crate::ServiceCommand::ProviderKey { command }) = &cli.command else {
        panic!("expected provider key command");
    };
    let generated = command.run(&cli).await.unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&generated).unwrap();
    assert_eq!(json["endpoint"], endpoint);
    let plan = parse(&generated);
    let document = plan.policy_document().unwrap();
    let policy = policies(&document);
    let slot = plan.authorize(&held, &policy).unwrap();
    assert_eq!(slot.identity.source(), SourceKind::ModelProvider);
    let entry: serde_json::Value = serde_json::from_str(&slot.entry()).unwrap();
    assert_eq!(entry["provider_id"], "bedrock");
    assert_eq!(entry["base_url"], format!("https://{host}"));
    assert_eq!(entry["secret_ref"], json["secret_ref"]);
    json["endpoint"] = "bedrock-us-west-2".into();
    assert!(serde_json::from_value::<Plan>(json.clone()).is_err());
    json["endpoint"] = "openai".into();
    let other = parse(&json.to_string());
    assert_ne!(other.identity().unwrap().1.key(), slot.identity.key());
    assert!(matches!(other.authorize(&held, &policy), Err(Error::Denied)));
    for changed in [
        document.replace(host, "api.openai.com"),
        document.replace(host, "bedrock-runtime.us-west-2.amazonaws.com"),
        document.replace(host, &format!(r#"{host}", "other.example"#)),
    ] {
        assert!(matches!(
            parse(&generated).authorize(&held, &policies(&changed)),
            Err(Error::Denied)
        ));
    }
}

#[test]
fn input_is_bounded_and_cannot_smuggle_another_line() {
    let test_input = KeyPair::new_user().public_key();
    for suffix in ["", "\n", "\r\n"] {
        let value = read_key(format!("{test_input}{suffix}").as_bytes()).unwrap();
        assert!(value.as_str() == test_input);
    }
    let bounded = format!("{}-._~+/==", "a".repeat(4088));
    assert_eq!(bounded.len(), 4096);
    assert!(read_key(format!("{bounded}\r\n").as_bytes()).unwrap().as_str() == bounded);
    for invalid in [
        "",
        "\n",
        " ",
        "\r",
        "\n\n",
        "a\nb",
        "a b",
        "a\tb",
        "a\0b",
        &"a".repeat(4097),
    ] {
        assert!(matches!(read_key(invalid.as_bytes()), Err(Error::Input)));
    }
}

async fn setup() -> (JetStreamTestServer, History, jetstream::stream::Stream) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let context = jetstream::new(server.client().await);
    let stream = context
        .create_stream(jetstream::stream::Config {
            name: CREDENTIAL_STREAM.to_owned(),
            subjects: vec!["credentials.events.v1.>".to_owned()],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let history = History::open(context, CREDENTIAL_STREAM).await.unwrap();
    (server, history, stream)
}

fn material() -> SecretString {
    SecretString::new(KeyPair::new_user().public_key()).unwrap()
}

#[tokio::test]
async fn enrollment_replays_through_release_and_only_exports_scoped_identifiers() {
    check_release(ProviderEndpoint::OpenAi).await;
}

#[tokio::test]
async fn bedrock_enrollment_replays_and_releases_only_in_the_approved_region() {
    check_release(ProviderEndpoint::BedrockUsEast1).await;
}

async fn check_release(endpoint: ProviderEndpoint) {
    let (_server, history, mut stream) = setup().await;
    let account = tenant();
    let plan = parse(&Plan::generate(account.as_str(), OWNER, endpoint).unwrap());
    let policy = policies(&plan.policy_document().unwrap());
    let held = owners(&account);
    let slot = plan.authorize(&held, &policy).unwrap();
    let store = InMemorySecretStore::default();
    assert!(matches!(history.active_entry(&slot).await, Err(Error::Inactive)));
    let original = material();
    history.enroll(&slot, &store, original.clone()).await.unwrap();
    let entry = history.active_entry(&slot).await.unwrap();
    assert!(!entry.contains(original.as_str()));
    let json: serde_json::Value = serde_json::from_str(&entry).unwrap();
    assert_eq!(json.as_object().unwrap().len(), 7);
    assert_eq!(json["credential_id"], slot.identity.id().to_string());
    assert_eq!(json["credential_owner"], OWNER);
    assert_eq!(json["tenant"], account.as_str());
    assert_eq!(json["parent_node_id"], OWNER);
    assert_eq!(json["provider_id"], endpoint.provider_id());
    assert_eq!(json["base_url"], endpoint.base_url());
    assert_eq!(json["secret_ref"].as_str().unwrap().len(), 43);
    assert!(history.enroll(&slot, &store, material()).await.is_err());
    assert_eq!(store.correlation_ids().await.len(), 1);
    assert_eq!(stream.info().await.unwrap().state.messages, 2);
    let subject = credential_event_subject(&slot.identity.key()).unwrap();
    for sequence in [1, 2] {
        let record = stream
            .get_first_raw_message_by_subject(subject.as_str(), sequence)
            .await
            .unwrap();
        assert!(
            !record
                .payload
                .windows(original.as_str().len())
                .any(|bytes| bytes == original.as_str().as_bytes())
        );
    }
    let audit = RecordingReleaseAudit::new();
    let sealer = XkeySealer::from_seed(&SecretString::new(XKey::new().seed().unwrap()).unwrap()).unwrap();
    let release = CredentialRelease::new(
        held,
        policy,
        JetStreamCredentialStates::new(stream),
        store,
        audit.clone(),
        sealer,
        SystemClock,
    );
    let request = |runtime: &str, host: &str| {
        ReleaseRequest::new(
            account.clone(),
            RuntimeServiceId::new(runtime).unwrap(),
            slot.identity.key(),
            ReleaseDestination::new(ReleaseHost::new(host).unwrap(), NonZeroU16::new(443).unwrap()),
            InjectionLocation::header("authorization").unwrap(),
            AuditCorrelationId::new(runtime).unwrap(),
        )
        .requiring_static_version(StaticVersionRequirement {
            expected: Some(CredentialVersion::initial()),
        })
    };
    for runtime in ["model-validator", "model-access"] {
        assert!(
            release
                .release(&request(runtime, endpoint.host()), &XKey::new().public_key())
                .await
                .unwrap()
                .static_version_attested()
        );
    }
    assert!(matches!(
        release
            .release(
                &request("model-access", "bedrock-runtime.us-west-2.amazonaws.com"),
                &XKey::new().public_key()
            )
            .await,
        Err(crate::CredentialReleaseError::Denied)
    ));
    assert_eq!(audit.releases().len(), 2);
    assert_eq!(audit.denials().len(), 1);
}

#[tokio::test]
async fn conflicting_store_material_never_becomes_releasable() {
    let (_server, history, stream) = setup().await;
    let account = tenant();
    let plan = parse(&proposed(&account));
    let policy = policies(&plan.policy_document().unwrap());
    let slot = plan.authorize(&owners(&account), &policy).unwrap();
    let store = InMemorySecretStore::default();
    store.put(slot.identity.clone(), material()).await.unwrap();
    assert!(matches!(
        history.enroll(&slot, &store, material()).await,
        Err(Error::Unconfirmed)
    ));
    assert!(matches!(history.active_entry(&slot).await, Err(Error::Inactive)));
    let pending = JetStreamCredentialStates::new(stream)
        .read(&slot.identity.key())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(releasable_version(&pending).unwrap(), None);
}

#[tokio::test]
async fn enrollment_with_the_openbao_write_policy_cannot_read_the_key() {
    use crate::openbao_fixture::{OpenBaoFixture, scoped_token};
    use trogon_credential_domain::CredentialRef;
    use trogon_secret_store::SecretStoreGet;

    let (_server, history, _stream) = setup().await;
    let account = tenant();
    let plan = parse(&proposed(&account));
    let policy = policies(&plan.policy_document().unwrap());
    let slot = plan.authorize(&owners(&account), &policy).unwrap();
    let openbao = OpenBaoFixture::start().await;
    let writer_token = scoped_token(
        &reqwest::Client::new(),
        &openbao.address,
        "provider-enrollment",
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../devops/openbao/policies/control-plane-write.hcl"
        )),
    )
    .await;
    let store = OpenBaoSecretStore::new(
        &openbao.address,
        writer_token.as_str(),
        OpenBaoTransport::PlaintextAllowed,
    )
    .unwrap();
    history.enroll(&slot, &store, material()).await.unwrap();
    assert!(history.active_entry(&slot).await.is_ok());
    let stored = CredentialRef::new(slot.identity, CredentialVersion::initial());
    assert!(store.get(&stored).await.is_err());
}
