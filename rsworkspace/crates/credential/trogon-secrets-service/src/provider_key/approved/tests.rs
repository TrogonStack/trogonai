use async_nats::jetstream::stream::Config;
use nkeys::KeyPair;
use trogon_credential_aggregate::{CREDENTIAL_EVENT_SUBJECT_PREFIX, CREDENTIAL_STREAM};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secret_store::InMemorySecretStore;
use trogon_std::fs::MemFs;

use super::*;
use crate::ServiceArgs;
use crate::fixtures::{OWNER, service_settings::complete_env, tenant};

const INVENTORY_STREAM: &str = "PROVIDER_CREDENTIAL_CUSTODY";
const INVENTORY_PREFIX: &str = "model-access.custody.credentials";
const PERSON: &str = "alice";

struct Fixture {
    request: Request,
    config: ServiceConfig,
    fs: MemFs,
    document: String,
    key_path: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::for_endpoint(ProviderEndpoint::OpenAi)
    }

    fn for_endpoint(endpoint: ProviderEndpoint) -> Self {
        let tenant = tenant();
        let plan = Plan::generate(tenant.as_str(), OWNER, endpoint).unwrap();
        let reference = serde_json::from_str::<serde_json::Value>(&plan).unwrap()["secret_ref"]
            .as_str()
            .unwrap()
            .to_owned();
        let key_path = std::env::temp_dir().join("mounted-provider-file");
        let encoded_path = toml::Value::String(key_path.to_str().unwrap().to_owned());
        let mut document = format!(
            "[[enrollments]]\ntenant = '{tenant}'\nperson = '{PERSON}'\nproject = '{OWNER}'\nsecret_ref = '{reference}'\nkey_file = {encoded_path}\n"
        );
        // Existing OpenAI approvals predate the endpoint field.
        if endpoint != ProviderEndpoint::OpenAi {
            document.push_str(&format!("endpoint = {}\n", serde_json::to_string(&endpoint).unwrap()));
        }
        let fs = MemFs::new();
        let config = ServiceConfig::resolve(&ServiceArgs::default(), &complete_env(), &fs).unwrap();
        fs.insert(
            &config.tenant_owners_file,
            format!("[tenants]\n'{tenant}' = ['{OWNER}']\n"),
        );
        fs.insert(
            &config.release_policies_file,
            serde_json::from_str::<Plan>(&plan).unwrap().policy_document().unwrap(),
        );
        Self {
            request: Request {
                tenant,
                person: PERSON.to_owned(),
                project: OWNER.to_owned(),
                reference,
            },
            config,
            fs,
            document,
            key_path,
        }
    }

    fn approve(&self) -> Result<Approval, Error> {
        self.request
            .authorize(Access::read(self.document.as_bytes())?, &self.config, &self.fs)
    }

    async fn recover(&self, context: &Context) -> Result<(), Error> {
        self.request
            .run(
                context,
                CREDENTIAL_STREAM,
                || async { self.approve() },
                async { Err::<InMemorySecretStore, _>(Error::Writer) },
                async |_| Err(Error::Input),
            )
            .await
    }
}

fn fixture_key() -> Result<SecretString, Error> {
    read_key(KeyPair::new_user().public_key().as_bytes())
}

async fn stream(context: &Context, name: &str, subjects: String) -> async_nats::jetstream::stream::Stream {
    context
        .create_stream(Config {
            name: name.to_owned(),
            subjects: vec![subjects],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .unwrap()
}

#[test]
fn approval_file_rejects_unknown_fields_invalid_rows_duplicate_slots_and_oversize_input() {
    let fixture = Fixture::new();
    let document = &fixture.document;
    assert!(fixture.approve().is_ok());
    for invalid in [
        format!("extra = true\n{document}"),
        format!("{document}extra = true\n"),
        format!("{document}endpoint = 'bedrock-us-east-2'\n"),
        format!("{document}{document}"),
        format!("{document}{}", document.replace(PERSON, "bob")),
        document.replace(&fixture.request.reference, "invalid"),
        document.replace(PERSON, "*"),
        document.replace(fixture.request.tenant.as_str(), "invalid"),
        document.replace(OWNER, "invalid/project"),
        format!("{}key_file = 'relative'\n", document.split("key_file").next().unwrap()),
        format!("{document}{}", " ".repeat(MAX_APPROVAL_BYTES as usize)),
    ] {
        assert!(matches!(Access::read(invalid.as_bytes()), Err(Error::Configuration)));
    }
}

#[test]
fn authorization_requires_exact_person_tenant_project_reference_owner_and_release_scope() {
    let fixture = Fixture::new();
    for request in [
        Request {
            person: "bob".to_owned(),
            ..fixture.request.clone()
        },
        Request {
            tenant: tenant(),
            ..fixture.request.clone()
        },
        Request {
            project: "another".to_owned(),
            ..fixture.request.clone()
        },
        Request {
            reference: "A".repeat(43),
            ..fixture.request.clone()
        },
    ] {
        let access = Access::read(fixture.document.as_bytes()).unwrap();
        assert!(matches!(
            request.authorize(access, &fixture.config, &fixture.fs),
            Err(Error::Denied)
        ));
    }
    let policy = fixture
        .fs
        .read_to_string(&fixture.config.release_policies_file)
        .unwrap();
    fixture.fs.insert(
        &fixture.config.release_policies_file,
        policy.replace("api.openai.com", "other.example"),
    );
    assert!(matches!(fixture.approve(), Err(Error::Denied)));
    fixture.fs.insert(&fixture.config.release_policies_file, policy);
    fixture.fs.insert(
        &fixture.config.tenant_owners_file,
        format!("[tenants]\n'{}' = ['{OWNER}']\n", tenant()),
    );
    assert!(matches!(fixture.approve(), Err(Error::Denied)));
}

#[tokio::test]
async fn approved_key_is_created_once_and_active_retries_skip_the_mount_and_writer() {
    check_approved_enrollment(Fixture::new()).await;
}

#[tokio::test]
async fn approved_bedrock_key_requires_the_planned_region_and_publishes_once() {
    let mut fixture = Fixture::for_endpoint(ProviderEndpoint::BedrockUsEast1);
    let approved = fixture.document.clone();
    fixture.document = approved.replace("bedrock-us-east-1", "bedrock-us-west-2");
    assert!(matches!(fixture.approve(), Err(Error::Configuration)));
    fixture.document = approved.replace("bedrock-us-east-1", "openai");
    assert!(matches!(fixture.approve(), Err(Error::Denied)));
    fixture.document = approved;
    check_approved_enrollment(fixture).await;
}

async fn check_approved_enrollment(fixture: Fixture) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let context = server.jetstream().await;
    let mut history = stream(
        &context,
        CREDENTIAL_STREAM,
        format!("{CREDENTIAL_EVENT_SUBJECT_PREFIX}.>"),
    )
    .await;
    assert!(matches!(fixture.recover(&context).await, Err(Error::History)));
    let mut inventory = stream(&context, INVENTORY_STREAM, format!("{INVENTORY_PREFIX}.*.*")).await;
    let store = InMemorySecretStore::default();
    fixture
        .request
        .run(
            &context,
            CREDENTIAL_STREAM,
            || async { fixture.approve() },
            async { Ok(store.clone()) },
            async |path| {
                assert!(path == fixture.key_path);
                fixture_key()
            },
        )
        .await
        .unwrap();
    fixture.recover(&context).await.unwrap();
    assert_eq!(store.correlation_ids().await.len(), 1);
    assert_eq!(history.info().await.unwrap().state.messages, 2);
    assert_eq!(inventory.info().await.unwrap().state.messages, 1);
    let row = inventory.get_raw_message(1).await.unwrap();
    assert!(row.payload.as_ref() == fixture.approve().unwrap().slot.entry().as_bytes());
    fixture.fs.remove(&fixture.config.release_policies_file);
    assert!(matches!(fixture.recover(&context).await, Err(Error::Configuration)));
}

#[tokio::test]
async fn withdrawn_approval_after_input_or_after_create_never_publishes_a_reference() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let context = server.jetstream().await;
    let mut history = stream(
        &context,
        CREDENTIAL_STREAM,
        format!("{CREDENTIAL_EVENT_SUBJECT_PREFIX}.>"),
    )
    .await;
    let mut inventory = stream(&context, INVENTORY_STREAM, format!("{INVENTORY_PREFIX}.*.*")).await;
    let fixture = Fixture::new();
    let store = InMemorySecretStore::default();
    let changed = std::sync::atomic::AtomicBool::new(false);
    let outcome = fixture
        .request
        .run(
            &context,
            CREDENTIAL_STREAM,
            || async {
                let mut approval = fixture.approve()?;
                if changed.load(std::sync::atomic::Ordering::SeqCst) {
                    approval.key_file = fixture.key_path.with_extension("replaced");
                }
                Ok(approval)
            },
            async { Ok(store.clone()) },
            async |_| {
                changed.store(true, std::sync::atomic::Ordering::SeqCst);
                fixture_key()
            },
        )
        .await;
    assert!(matches!(outcome, Err(Error::Denied)));
    assert_eq!(history.info().await.unwrap().state.messages, 0);
    let outcome = fixture
        .request
        .run(
            &context,
            CREDENTIAL_STREAM,
            || async {
                if !store.correlation_ids().await.is_empty() {
                    return Err(Error::Denied);
                }
                fixture.approve()
            },
            async { Ok(store.clone()) },
            async |_| fixture_key(),
        )
        .await;
    assert!(matches!(outcome, Err(Error::Denied)));
    assert_eq!(store.correlation_ids().await.len(), 1);
    assert_eq!(history.info().await.unwrap().state.messages, 1);
    assert_eq!(inventory.info().await.unwrap().state.messages, 0);
    assert!(matches!(fixture.recover(&context).await, Err(Error::Inactive)));
}

#[tokio::test]
async fn late_withdrawal_stops_publication_and_a_reauthorized_retry_recovers_the_active_slot() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let context = server.jetstream().await;
    let history = stream(
        &context,
        CREDENTIAL_STREAM,
        format!("{CREDENTIAL_EVENT_SUBJECT_PREFIX}.>"),
    )
    .await;
    let mut inventory = stream(&context, INVENTORY_STREAM, format!("{INVENTORY_PREFIX}.*.*")).await;
    let fixture = Fixture::new();
    let store = InMemorySecretStore::default();
    let outcome = fixture
        .request
        .run(
            &context,
            CREDENTIAL_STREAM,
            || async {
                if history.get_info().await.unwrap().state.messages == 2 {
                    return Err(Error::Denied);
                }
                fixture.approve()
            },
            async { Ok(store.clone()) },
            async |_| fixture_key(),
        )
        .await;
    assert!(matches!(outcome, Err(Error::Denied)));
    assert_eq!(inventory.info().await.unwrap().state.messages, 0);
    fixture.recover(&context).await.unwrap();
    assert_eq!(inventory.info().await.unwrap().state.messages, 1);
    assert_eq!(store.correlation_ids().await.len(), 1);
    assert_eq!(history.get_info().await.unwrap().state.messages, 2);

    let conflict = Fixture::new();
    let target = format!(
        "{INVENTORY_PREFIX}.{}.{}",
        conflict.request.tenant, conflict.request.reference
    );
    context
        .publish(target, fixture.approve().unwrap().slot.entry().into())
        .await
        .unwrap()
        .await
        .unwrap();
    assert!(matches!(conflict.recover(&context).await, Err(Error::Occupied)));
    assert_eq!(history.get_info().await.unwrap().state.messages, 2);
}

#[tokio::test]
async fn matching_inventory_without_credential_history_cannot_initiate_a_new_write() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let context = server.jetstream().await;
    let history = stream(
        &context,
        CREDENTIAL_STREAM,
        format!("{CREDENTIAL_EVENT_SUBJECT_PREFIX}.>"),
    )
    .await;
    let inventory = stream(&context, INVENTORY_STREAM, format!("{INVENTORY_PREFIX}.*.*")).await;
    let fixture = Fixture::new();
    let target = format!(
        "{INVENTORY_PREFIX}.{}.{}",
        fixture.request.tenant, fixture.request.reference
    );
    context
        .publish(target, fixture.approve().unwrap().slot.entry().into())
        .await
        .unwrap()
        .await
        .unwrap();

    assert!(matches!(fixture.recover(&context).await, Err(Error::Occupied)));
    assert_eq!(history.get_info().await.unwrap().state.messages, 0);
    assert_eq!(inventory.get_info().await.unwrap().state.messages, 1);
}

#[tokio::test]
async fn writer_endpoint_recovers_a_confirmed_activation_only_for_the_approved_person() {
    check_writer_endpoint(Fixture::new()).await;
}

#[tokio::test]
async fn bedrock_writer_endpoint_rechecks_the_approved_person_on_recovery() {
    check_writer_endpoint(Fixture::for_endpoint(ProviderEndpoint::BedrockUsEast1)).await;
}

async fn check_writer_endpoint(fixture: Fixture) {
    use crate::provider_key::endpoint;
    use buffa::Message;
    use grpc_nats_micro::{ContentType, ReplyError, status_codec::decode_reply};
    use trogonai_proto::google::rpc::Code;
    use trogonai_proto::model_access::provider_management::v1alpha1::{
        EnrollApprovedCredentialRequest, EnrollApprovedCredentialResponse,
    };
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let client = server.client().await;
    let context = async_nats::jetstream::new(client.clone());
    stream(
        &context,
        CREDENTIAL_STREAM,
        format!("{CREDENTIAL_EVENT_SUBJECT_PREFIX}.>"),
    )
    .await;
    let inventory = stream(&context, INVENTORY_STREAM, format!("{INVENTORY_PREFIX}.*.*")).await;
    let history = History::open(context.clone(), CREDENTIAL_STREAM).await.unwrap();
    let slot = fixture.approve().unwrap().slot;
    history
        .enroll(&slot, &InMemorySecretStore::default(), fixture_key().unwrap())
        .await
        .unwrap();

    // Only non-secret access records exist on disk. Recovery needs no mounted key.
    let directory = std::env::temp_dir().join(format!("provider-enrollment-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    let access = directory.join("approvals.toml");
    let mut config = fixture.config.clone();
    config.tenant_owners_file = directory.join("owners.toml");
    config.release_policies_file = directory.join("policies.toml");
    std::fs::write(&access, &fixture.document).unwrap();
    std::fs::write(
        &config.tenant_owners_file,
        fixture.fs.read_to_string(&fixture.config.tenant_owners_file).unwrap(),
    )
    .unwrap();
    std::fs::write(
        &config.release_policies_file,
        fixture
            .fs
            .read_to_string(&fixture.config.release_policies_file)
            .unwrap(),
    )
    .unwrap();
    let service = endpoint::start(&client, config, access.clone()).await.unwrap();
    let tenant = &fixture.request.tenant;
    let enrollment = EnrollApprovedCredentialRequest {
        parent_node_id: OWNER.to_owned(),
        secret_ref: fixture.request.reference.clone(),
    };
    let call = async |person: &str| {
        let relay = async_nats::ConnectOptions::new()
            .custom_inbox_prefix(format!("_INBOX.{tenant}.person.{person}"))
            .connect(server.address())
            .await
            .unwrap();
        let subject =
            format!("{tenant}.model_access.v1.person.{person}.ProviderEnrollmentService.EnrollApprovedCredential");
        let reply = relay.request(subject, enrollment.encode_to_vec().into()).await.unwrap();
        decode_reply::<EnrollApprovedCredentialResponse>(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf)
    };
    assert!(
        matches!(call("bob").await,Err(ReplyError::Service(error)) if error.code().code() == Code::PERMISSION_DENIED)
    );
    assert_eq!(inventory.get_info().await.unwrap().state.messages, 0);
    for _ in 0..2 {
        assert_eq!(call(PERSON).await.unwrap().secret_ref, fixture.request.reference);
    }
    assert_eq!(inventory.get_info().await.unwrap().state.messages, 1);
    std::fs::write(&access, "enrollments = []").unwrap();
    assert!(
        matches!(call(PERSON).await,Err(ReplyError::Service(error)) if error.code().code() == Code::PERMISSION_DENIED)
    );
    service.stop().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}
