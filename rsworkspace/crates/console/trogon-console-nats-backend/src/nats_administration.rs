//! Scoped, read-only NATS environment inventory.
//!
//! The browser-facing relay authenticates the caller. This worker accepts only
//! its configured environment and derives every observation from the live NATS
//! client or the configured monitoring endpoint. It never accepts server URLs,
//! credentials, seeds, subjects, or arbitrary protocol operations.
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use buffa::{Inline, MessageField};
use futures_util::StreamExt;
use grpc_nats_micro::{ContentType, ServiceFault};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use trogon_audit::{
    Actor, AuditName, AuditWriter, DecisionFacts, DecisionOutcome, Disposition, Enforcement, JetStreamSink, ReadOnly,
    Record, RecordScope, Stamper, Surface, WriterConfig, WriterId, WriterIdentity, ensure_audit_stream,
};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken as ValidatedNatsToken;
use trogon_secrets_client::TenantAccount;
use trogon_std::{time::SystemClock, uuid::UuidV7Generator};
use trogonai_proto::google::rpc::Code;
use trogonai_proto::nats_administration::administration::v1alpha1::{
    Account, AccountInventory, Consumer, ConsumerInventory, EnvironmentHealth, EnvironmentHealthState,
    GetEnvironmentInventoryRequest, GetEnvironmentInventoryResponse, InventorySection, InventorySectionState,
    KeyValueBucket, KeyValueBucketInventory, LeafNode, LeafNodeInventory, ObjectStore, ObjectStoreInventory, Operator,
    OperatorInventory, Stream, StreamInventory,
};
use url::Url;

use crate::settings_rpc::{self, Caller, SettingsError, fault, unavailable};

pub(crate) const SERVICE: &str = "NatsAdministrationService";
pub(crate) const METHOD: &str = "GetEnvironmentInventory";
const MAX_ITEMS: usize = 256;
const MAX_MONITORING_BYTES: usize = 1024 * 1024;
const MONITORING_TIMEOUT: Duration = Duration::from_secs(2);
type InventorySectionField = MessageField<InventorySection, Inline<InventorySection>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    environment: Environment,
    #[serde(default)]
    readers: Vec<Reader>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Environment {
    environment_id: String,
    monitoring_url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reader {
    tenant: String,
    person: String,
}

impl Policy {
    async fn load(path: &Path) -> Result<Self, SettingsError> {
        let policy: Self = crate::operator::load_policy(path).await?;
        if !validate_environment_id(&policy.environment.environment_id)
            || validate_monitoring_url(&policy.environment.monitoring_url).is_none()
        {
            return Err(SettingsError::Policy);
        }
        for reader in &policy.readers {
            TenantAccount::parse(&reader.tenant).map_err(|_| SettingsError::Policy)?;
            SubjectPrincipal::from_tokens("person", &reader.person).map_err(|_| SettingsError::Policy)?;
        }
        Ok(policy)
    }

    fn allows(&self, caller: &Caller, environment_id: &str) -> bool {
        self.environment.environment_id == environment_id
            && self
                .readers
                .iter()
                .any(|reader| reader.tenant == caller.tenant.as_str() && reader.person == caller.person.id().as_str())
    }
}

pub(crate) fn validate_environment_id(value: &str) -> bool {
    (1..=256).contains(&value.len())
        && !value.contains(['.', '*', '>'])
        && !value.chars().any(|ch| ch.is_whitespace() || ch.is_control())
}

pub(crate) fn validate_monitoring_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "::1"));
    if !matches!(url.scheme(), "http" | "https")
        || (url.scheme() == "http" && !loopback)
        || url.username() != ""
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
        || url.port().is_some_and(|port| port == 0)
    {
        return None;
    }
    Some(url)
}

pub(crate) fn matches_inventory(
    request: &GetEnvironmentInventoryRequest,
    response: &GetEnvironmentInventoryResponse,
) -> bool {
    let Some(health) = response.health.as_option() else {
        return false;
    };
    if health.environment_id != request.environment_id
        || health.server_id.is_empty()
        || health.server_name.is_empty()
        || health.version.is_empty()
        || health.state.as_known() == Some(EnvironmentHealthState::Unspecified)
    {
        return false;
    }
    let section_ok = |section: Option<&InventorySection>| {
        section.is_some_and(|section| {
            section
                .state
                .as_known()
                .is_some_and(|state| state != InventorySectionState::Unspecified)
        })
    };
    let (Some(operators), Some(accounts), Some(streams), Some(consumers), Some(key_values), Some(objects), Some(leafs)) = (
        response.operators.as_option(),
        response.accounts.as_option(),
        response.streams.as_option(),
        response.consumers.as_option(),
        response.key_value_buckets.as_option(),
        response.object_stores.as_option(),
        response.leaf_nodes.as_option(),
    ) else {
        return false;
    };
    section_ok(operators.section.as_option())
        && section_ok(accounts.section.as_option())
        && section_ok(streams.section.as_option())
        && section_ok(consumers.section.as_option())
        && section_ok(key_values.section.as_option())
        && section_ok(objects.section.as_option())
        && section_ok(leafs.section.as_option())
        && operators.operators.len() <= MAX_ITEMS
        && accounts.accounts.len() <= MAX_ITEMS
        && streams.streams.len() <= MAX_ITEMS
        && consumers.consumers.len() <= MAX_ITEMS
        && key_values.buckets.len() <= MAX_ITEMS
        && objects.object_stores.len() <= MAX_ITEMS
        && leafs.leaf_nodes.len() <= MAX_ITEMS
}

#[derive(Default, Deserialize)]
struct Varz {
    #[serde(default)]
    server_id: String,
    #[serde(default)]
    trusted_operators_claim: Vec<OperatorClaim>,
}

#[derive(Default, Deserialize)]
struct OperatorClaim {
    #[serde(default)]
    sub: String,
    #[serde(default)]
    iss: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    exp: i64,
    #[serde(default)]
    nats: OperatorNats,
}

#[derive(Default, Deserialize)]
struct OperatorNats {
    #[serde(default)]
    public_key: String,
}

#[derive(Default, Deserialize)]
struct AccountzList {
    #[serde(default)]
    server_id: String,
    #[serde(default)]
    accounts: Vec<String>,
}

#[derive(Default, Deserialize)]
struct AccountzDetail {
    #[serde(default)]
    server_id: String,
    #[serde(default)]
    account_detail: Option<AccountDetail>,
}

#[derive(Default, Deserialize)]
struct AccountDetail {
    #[serde(default)]
    account_name: String,
    #[serde(default)]
    name_tag: String,
    #[serde(default)]
    is_system: bool,
    #[serde(default)]
    expired: bool,
    #[serde(default)]
    complete: bool,
    #[serde(default)]
    jetstream_enabled: bool,
    #[serde(default)]
    leafnode_connections: u64,
    #[serde(default)]
    client_connections: u64,
    #[serde(default)]
    subscriptions: u64,
}

#[derive(Default, Deserialize)]
struct Leafz {
    #[serde(default)]
    server_id: String,
    #[serde(default)]
    leafs: Vec<LeafInfo>,
}

#[derive(Default, Deserialize)]
struct LeafInfo {
    #[serde(default)]
    account: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    is_spoke: bool,
    #[serde(default)]
    is_isolated: bool,
    #[serde(default)]
    ip: String,
    #[serde(default)]
    port: u32,
    #[serde(default)]
    rtt: String,
    #[serde(default)]
    in_msgs: u64,
    #[serde(default)]
    out_msgs: u64,
    #[serde(default)]
    in_bytes: u64,
    #[serde(default)]
    out_bytes: u64,
    #[serde(default)]
    subscriptions: u64,
    #[serde(default)]
    websocket: bool,
    #[serde(default)]
    compression: String,
}

struct InventoryService {
    client: async_nats::Client,
    jetstream: async_nats::jetstream::Context,
    http: reqwest::Client,
    access: PathBuf,
    audit: AuditWriter<JetStreamSink<async_nats::jetstream::Context>>,
    stamper: Stamper<SystemClock, UuidV7Generator>,
    shutdown: CancellationToken,
}

impl Drop for InventoryService {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl InventoryService {
    async fn monitoring<T: serde::de::DeserializeOwned>(
        &self,
        base: &Url,
        path: &str,
        account: Option<&str>,
    ) -> Result<T, ()> {
        let mut url = base.clone();
        url.set_path(path);
        if let Some(account) = account {
            url.query_pairs_mut().append_pair("acc", account);
        }
        let reply = self
            .http
            .get(url)
            .timeout(MONITORING_TIMEOUT)
            .send()
            .await
            .map_err(|_| ())?;
        if !reply.status().is_success() {
            return Err(());
        }
        let bytes = reply.bytes().await.map_err(|_| ())?;
        if bytes.len() > MAX_MONITORING_BYTES {
            return Err(());
        }
        serde_json::from_slice(&bytes).map_err(|_| ())
    }

    async fn stream_rows(&self) -> Result<Vec<async_nats::jetstream::stream::Info>, ()> {
        let mut rows = Vec::new();
        let mut source = self.jetstream.streams();
        while let Some(row) = source.next().await {
            rows.push(row.map_err(|_| ())?);
            if rows.len() > MAX_ITEMS {
                return Err(());
            }
        }
        rows.sort_by(|left, right| left.config.name.cmp(&right.config.name));
        Ok(rows)
    }

    async fn consumer_rows(
        &self,
        streams: &[async_nats::jetstream::stream::Info],
    ) -> Result<Vec<async_nats::jetstream::consumer::Info>, ()> {
        let mut rows = Vec::new();
        for stream in streams {
            let handle = self.jetstream.get_stream(&stream.config.name).await.map_err(|_| ())?;
            let mut source = handle.consumers();
            while let Some(row) = source.next().await {
                rows.push(row.map_err(|_| ())?);
                if rows.len() > MAX_ITEMS {
                    return Err(());
                }
            }
        }
        rows.sort_by(|left, right| {
            (left.stream_name.as_str(), left.name.as_str()).cmp(&(right.stream_name.as_str(), right.name.as_str()))
        });
        Ok(rows)
    }

    async fn audit(&self, caller: &Caller, environment_id: &str, permitted: bool) -> Result<(), ()> {
        let actor = Actor::HumanSession {
            subject: AuditName::new(caller.person.id().as_str()).map_err(|_| ())?,
            issuer: AuditName::new("nats-administration").map_err(|_| ())?,
        };
        let scope = RecordScope::new(
            AuditName::new(caller.tenant.as_str()).map_err(|_| ())?,
            ValidatedNatsToken::new("nats-administration").map_err(|_| ())?,
            actor,
        )
        .with_request_id(AuditName::new(environment_id).map_err(|_| ())?);
        let outcome = if permitted {
            DecisionOutcome::Allow(Enforcement::Enforce)
        } else {
            DecisionOutcome::Deny
        };
        let mut facts = DecisionFacts::new(
            Surface::NatsAdministration,
            AuditName::new(METHOD).map_err(|_| ())?,
            outcome,
        );
        facts.read_only = ReadOnly::Declared;
        let record = Record::decision(scope, facts, self.stamper.stamp());
        match self.audit.write(record).await {
            Ok(Disposition::Queued | Disposition::Stored) => Ok(()),
            _ => Err(()),
        }
    }

    async fn inventory(
        &self,
        caller: &Caller,
        request: &GetEnvironmentInventoryRequest,
    ) -> Result<GetEnvironmentInventoryResponse, ServiceFault> {
        let policy = Policy::load(&self.access).await.map_err(|_| unavailable())?;
        let permitted = policy.allows(caller, &request.environment_id);
        let _ = self.audit(caller, &request.environment_id, permitted).await;
        if !permitted {
            return Err(fault(Code::PERMISSION_DENIED, "NATS inventory access denied"));
        }

        let server = self.client.server_info();
        if server.server_id.is_empty() || server.version.is_empty() {
            return Err(unavailable());
        }

        let monitoring = validate_monitoring_url(&policy.environment.monitoring_url).ok_or_else(unavailable)?;
        let (varz, accountz, leafz) = tokio::join!(
            self.monitoring::<Varz>(&monitoring, "varz", None),
            self.monitoring::<AccountzList>(&monitoring, "accountz", None),
            self.monitoring::<Leafz>(&monitoring, "leafz", None)
        );

        let operators = match &varz {
            Ok(value) => OperatorInventory {
                section: redacted_section(),
                operators: value
                    .trusted_operators_claim
                    .iter()
                    .map(|claim| Operator {
                        public_key: if claim.nats.public_key.is_empty() {
                            claim.sub.clone()
                        } else {
                            claim.nats.public_key.clone()
                        },
                        name: non_empty(&claim.name),
                        issuer: non_empty(&claim.iss),
                        expires_at_unix_seconds: (claim.exp > 0).then_some(claim.exp),
                    })
                    .collect(),
            },
            Err(_) => OperatorInventory {
                section: unavailable_section("monitoring endpoint unavailable"),
                operators: Vec::new(),
            },
        };

        let accounts = match self.account_inventory(&monitoring, &accountz).await {
            Ok(value) => value,
            Err(_) => AccountInventory {
                section: unavailable_section("monitoring endpoint unavailable"),
                accounts: Vec::new(),
            },
        };
        let leaf_nodes = match (&leafz, &varz) {
            (Ok(value), Ok(base)) => {
                let section = if value.server_id == base.server_id {
                    observed_section()
                } else {
                    stale_section("monitoring endpoint server identity changed")
                };
                LeafNodeInventory {
                    section,
                    leaf_nodes: value
                        .leafs
                        .iter()
                        .map(|leaf| LeafNode {
                            account: leaf.account.clone(),
                            name: non_empty(&leaf.name),
                            address: non_empty(&leaf.ip),
                            port: leaf.port,
                            round_trip_time: non_empty(&leaf.rtt),
                            is_spoke: leaf.is_spoke,
                            is_isolated: leaf.is_isolated,
                            websocket: leaf.websocket,
                            compression: non_empty(&leaf.compression),
                            subscriptions: leaf.subscriptions,
                            inbound_messages: leaf.in_msgs,
                            outbound_messages: leaf.out_msgs,
                            inbound_bytes: leaf.in_bytes,
                            outbound_bytes: leaf.out_bytes,
                        })
                        .collect(),
                }
            }
            _ => LeafNodeInventory {
                section: unavailable_section("monitoring endpoint unavailable"),
                leaf_nodes: Vec::new(),
            },
        };

        let stream_rows = self.stream_rows().await;
        let streams = match &stream_rows {
            Ok(rows) => StreamInventory {
                section: observed_section(),
                streams: rows
                    .iter()
                    .map(|info| Stream {
                        name: info.config.name.clone(),
                        subjects: info.config.subjects.clone(),
                        messages: info.state.messages,
                        bytes: info.state.bytes,
                        consumer_count: u32::try_from(info.state.consumer_count).unwrap_or(u32::MAX),
                        storage: storage_name(info.config.storage).to_owned(),
                        replicas: u32::try_from(info.config.num_replicas).unwrap_or(u32::MAX),
                    })
                    .collect(),
            },
            Err(_) => StreamInventory {
                section: unavailable_section("JetStream stream inventory unavailable"),
                streams: Vec::new(),
            },
        };

        let consumers = match (
            &stream_rows,
            self.consumer_rows(stream_rows.as_deref().unwrap_or_default()).await,
        ) {
            (Ok(_), Ok(rows)) => ConsumerInventory {
                section: observed_section(),
                consumers: rows
                    .iter()
                    .map(|info| Consumer {
                        stream_name: info.stream_name.clone(),
                        name: info.name.clone(),
                        ack_pending: info.num_ack_pending as u64,
                        redelivered: info.num_redelivered as u64,
                        waiting: info.num_waiting as u64,
                        pending: info.num_pending,
                        delivered_consumer_sequence: info.delivered.consumer_sequence,
                        delivered_stream_sequence: info.delivered.stream_sequence,
                        ack_floor_consumer_sequence: info.ack_floor.consumer_sequence,
                        ack_floor_stream_sequence: info.ack_floor.stream_sequence,
                    })
                    .collect(),
            },
            _ => ConsumerInventory {
                section: unavailable_section("JetStream consumer inventory unavailable"),
                consumers: Vec::new(),
            },
        };

        let key_value_buckets = match self
            .key_value_inventory(stream_rows.as_deref().unwrap_or_default())
            .await
        {
            Ok(rows) => KeyValueBucketInventory {
                section: observed_section(),
                buckets: rows,
            },
            Err(_) => KeyValueBucketInventory {
                section: unavailable_section("JetStream KV inventory unavailable"),
                buckets: Vec::new(),
            },
        };
        let object_stores = match self
            .object_store_inventory(stream_rows.as_deref().unwrap_or_default())
            .await
        {
            Ok(rows) => ObjectStoreInventory {
                section: observed_section(),
                object_stores: rows,
            },
            Err(_) => ObjectStoreInventory {
                section: unavailable_section("JetStream Object Store inventory unavailable"),
                object_stores: Vec::new(),
            },
        };

        let complete = [
            &operators.section,
            &accounts.section,
            &streams.section,
            &consumers.section,
            &key_value_buckets.section,
            &object_stores.section,
            &leaf_nodes.section,
        ]
        .into_iter()
        .all(|section| {
            matches!(
                section.as_option().map(|value| value.state.as_known()),
                Some(Some(
                    InventorySectionState::Observed | InventorySectionState::ObservedRedacted
                ))
            )
        });
        let server_name = if server.server_name.is_empty() {
            server.server_id.clone()
        } else {
            server.server_name.clone()
        };
        let health = EnvironmentHealth {
            environment_id: policy.environment.environment_id,
            state: if complete {
                EnvironmentHealthState::Healthy
            } else {
                EnvironmentHealthState::Degraded
            }
            .into(),
            server_id: server.server_id.clone(),
            server_name,
            version: server.version.clone(),
            cluster: server.cluster.clone(),
            domain: server.domain.clone(),
            jetstream_enabled: server.jetstream,
        };

        Ok(GetEnvironmentInventoryResponse {
            health: health.into(),
            operators: operators.into(),
            accounts: accounts.into(),
            streams: streams.into(),
            consumers: consumers.into(),
            key_value_buckets: key_value_buckets.into(),
            object_stores: object_stores.into(),
            leaf_nodes: leaf_nodes.into(),
        })
    }

    async fn account_inventory(&self, base: &Url, list: &Result<AccountzList, ()>) -> Result<AccountInventory, ()> {
        let Ok(list) = list else {
            return Ok(AccountInventory {
                section: unavailable_section("monitoring endpoint unavailable"),
                accounts: Vec::new(),
            });
        };
        if list.accounts.len() > MAX_ITEMS {
            return Ok(AccountInventory {
                section: unavailable_section("account inventory exceeds the bounded page"),
                accounts: Vec::new(),
            });
        }
        let mut rows = Vec::new();
        let mut stale = false;
        for account in &list.accounts {
            let detail: AccountzDetail = self.monitoring(base, "accountz", Some(account)).await?;
            if detail.server_id != list.server_id {
                stale = true;
            }
            let Some(detail) = detail.account_detail else {
                return Ok(AccountInventory {
                    section: unavailable_section("account detail unavailable"),
                    accounts: Vec::new(),
                });
            };
            rows.push(Account {
                account_id: detail.account_name,
                name: non_empty(&detail.name_tag),
                is_system: detail.is_system,
                expired: detail.expired,
                complete: detail.complete,
                jetstream_enabled: detail.jetstream_enabled,
                leafnode_connections: detail.leafnode_connections,
                client_connections: detail.client_connections,
                subscriptions: detail.subscriptions,
            });
        }
        Ok(AccountInventory {
            section: if stale {
                stale_section("account detail server identity changed")
            } else {
                redacted_section()
            },
            accounts: rows,
        })
    }

    async fn key_value_inventory(
        &self,
        streams: &[async_nats::jetstream::stream::Info],
    ) -> Result<Vec<KeyValueBucket>, ()> {
        let mut rows = Vec::new();
        for stream in streams {
            let Some(bucket) = stream.config.name.strip_prefix("KV_") else {
                continue;
            };
            let store = self.jetstream.get_key_value(bucket).await.map_err(|_| ())?;
            let status = store.status().await.map_err(|_| ())?;
            rows.push(KeyValueBucket {
                bucket: bucket.to_owned(),
                description: status.info.config.description.clone(),
                messages: status.info.state.messages,
                bytes: status.info.state.bytes,
                history: status.info.config.max_messages_per_subject,
                max_bytes: status.info.config.max_bytes,
                storage: storage_name(status.info.config.storage).to_owned(),
                replicas: u32::try_from(status.info.config.num_replicas).map_err(|_| ())?,
            });
        }
        Ok(rows)
    }

    async fn object_store_inventory(
        &self,
        streams: &[async_nats::jetstream::stream::Info],
    ) -> Result<Vec<ObjectStore>, ()> {
        let mut rows = Vec::new();
        for stream in streams {
            let Some(bucket) = stream.config.name.strip_prefix("OBJ_") else {
                continue;
            };
            self.jetstream.get_object_store(bucket).await.map_err(|_| ())?;
            rows.push(ObjectStore {
                bucket: bucket.to_owned(),
                description: stream.config.description.clone(),
                messages: stream.state.messages,
                bytes: stream.state.bytes,
                max_bytes: stream.config.max_bytes,
                storage: storage_name(stream.config.storage).to_owned(),
                replicas: u32::try_from(stream.config.num_replicas).map_err(|_| ())?,
            });
        }
        Ok(rows)
    }
}

impl settings_rpc::Operation for InventoryService {
    const NAMESPACE: &'static str = "nats";
    const SERVICE: &'static str = SERVICE;
    const METHOD: &'static str = METHOD;
    const DESCRIPTION: &'static str = "Reads live NATS environment health and inventory";

    async fn call(&self, caller: &Caller, bytes: &[u8], encoding: ContentType) -> Result<Vec<u8>, ServiceFault> {
        let invalid = || ServiceFault::invalid_argument("invalid NATS inventory request");
        let request: GetEnvironmentInventoryRequest = encoding.decode(bytes).map_err(|_| invalid())?;
        if !validate_environment_id(&request.environment_id) {
            return Err(invalid());
        }
        let response = self.inventory(caller, &request).await?;
        encoding.encode(&response).map_err(|_| unavailable())
    }
}

pub(crate) async fn serve(
    client: &async_nats::Client,
    access: PathBuf,
) -> Result<async_nats::service::Service, SettingsError> {
    Policy::load(&access).await?;
    let jetstream = async_nats::jetstream::new(client.clone());
    ensure_audit_stream(&jetstream, trogon_audit::AuditStream::Audit, NonZeroUsize::MIN)
        .await
        .map_err(|_| SettingsError::Serve)?;
    let identity = WriterIdentity::new(
        WriterId::new("nats-administration").map_err(|_| SettingsError::Endpoint)?,
        ValidatedNatsToken::new("nats-administration").map_err(|_| SettingsError::Endpoint)?,
        AuditName::new("platform").map_err(|_| SettingsError::Endpoint)?,
        ValidatedNatsToken::new("nats-administration").map_err(|_| SettingsError::Endpoint)?,
    );
    let stamper = Stamper::new(SystemClock, UuidV7Generator);
    let audit = AuditWriter::new(
        JetStreamSink::with_defaults(jetstream.clone()),
        identity,
        WriterConfig::default(),
        &stamper,
    );
    let shutdown = CancellationToken::new();
    audit.spawn_drain(shutdown.clone());
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(MONITORING_TIMEOUT)
        .build()
        .map_err(|_| SettingsError::Serve)?;
    settings_rpc::serve_on(
        client,
        InventoryService {
            client: client.clone(),
            jetstream,
            http,
            access,
            audit,
            stamper,
            shutdown,
        },
        "*.nats.v1.person.*",
    )
    .await
}

fn non_empty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

fn storage_name(value: async_nats::jetstream::stream::StorageType) -> &'static str {
    match value {
        async_nats::jetstream::stream::StorageType::File => "file",
        async_nats::jetstream::stream::StorageType::Memory => "memory",
    }
}

fn section(state: InventorySectionState, reason: &str) -> InventorySectionField {
    InventorySection {
        state: state.into(),
        reason: non_empty(reason),
    }
    .into()
}

fn observed_section() -> InventorySectionField {
    section(InventorySectionState::Observed, "")
}

fn redacted_section() -> InventorySectionField {
    section(
        InventorySectionState::ObservedRedacted,
        "raw claims and credential material omitted",
    )
}

fn stale_section(reason: &str) -> InventorySectionField {
    section(InventorySectionState::Stale, reason)
}

fn unavailable_section(reason: &str) -> InventorySectionField {
    section(InventorySectionState::Unavailable, reason)
}

#[cfg(test)]
#[path = "nats_administration_tests.rs"]
mod nats_administration_tests;
