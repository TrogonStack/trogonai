use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::Result;
use board_domain::board::{AccessContext, Permission, Principal};
use board_domain::gateway_ingress::{GatewayIntegration, GatewayPoisonDelivery, ProviderLocation};
use board_runtime::access::Caller;
use board_runtime::gateway_ingress::{
    DEFAULT_GATEWAY_POISON_RETENTION, GatewayCommandContext, GatewayCommandError, GatewayCommandExecutor,
    GatewayDelivery, GatewayFailure, GatewayIdentityResolver, GatewayIngress, GatewayIngressConfig,
    GatewayIngressHandle, GatewayStreamBinding, GatewayTranslator, TranslatedCommand,
};
use board_server::auth::Authority;
use connectrpc::{ConnectError, ErrorCode, Protocol};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use ulid::Ulid;

fn integration() -> api::GatewayIntegration {
    api::GatewayIntegration {
        source: "slack".into(),
        integration_id: "support".into(),
        ..Default::default()
    }
}

fn slack_channel(channel_id: &str) -> api::GatewayLocation {
    api::GatewayLocation {
        location: Some(api::gateway_location::Location::SlackChannel(Box::new(
            api::GatewaySlackChannel {
                team_id: "T01".into(),
                channel_id: channel_id.into(),
                ..Default::default()
            },
        ))),
        ..Default::default()
    }
}

fn github_repository(repository_id: u64) -> api::GatewayLocation {
    api::GatewayLocation {
        location: Some(api::gateway_location::Location::GithubRepository(Box::new(
            api::GatewayGitHubRepository {
                repository_id,
                ..Default::default()
            },
        ))),
        ..Default::default()
    }
}

fn bind(
    board: &str,
    integration: api::GatewayIntegration,
    location: api::GatewayLocation,
) -> api::BindGatewayLocationRequest {
    api::BindGatewayLocationRequest {
        board_id: board.into(),
        integration: buffa::MessageField::some(integration),
        location: buffa::MessageField::some(location),
        ..Default::default()
    }
}

fn unbind(board: &str, location: api::GatewayLocation) -> api::UnbindGatewayLocationRequest {
    api::UnbindGatewayLocationRequest {
        board_id: board.into(),
        integration: buffa::MessageField::some(integration()),
        location: buffa::MessageField::some(location),
        ..Default::default()
    }
}

fn list(board: &str) -> api::ListGatewayBindingsRequest {
    api::ListGatewayBindingsRequest {
        board_id: board.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn board_managers_bind_list_and_unbind_gateway_locations() -> Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let observer = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.observer), None)?;
    let anonymous = board_client::connect(&endpoint, Protocol::Connect, None, None)?;
    let board = format!("brd-{}", Ulid::generate().to_string().to_lowercase());
    owner
        .mutate_board(serde_json::from_value(
            serde_json::json!({"boardId":board,"createName":"Support"}),
        )?)
        .await?;

    let bound = owner
        .bind_gateway_location(bind(&board, integration(), slack_channel("C01")))
        .await?
        .into_owned();
    assert_eq!(bound.board_id, board);
    assert_eq!(bound.location.into_option(), Some(slack_channel("C01")));
    let github = api::GatewayIntegration {
        source: "github".into(),
        integration_id: "app".into(),
        ..Default::default()
    };
    owner
        .bind_gateway_location(bind(&board, github.clone(), github_repository(42)))
        .await?;

    let listed = owner.list_gateway_bindings(list(&board)).await?.into_owned();
    let entries = listed
        .entries
        .iter()
        .map(|entry| {
            (
                entry.integration.clone().into_option().unwrap().source,
                entry.location.clone().into_option().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        entries,
        [
            ("github".to_owned(), github_repository(42)),
            ("slack".to_owned(), slack_channel("C01"))
        ]
    );

    let taken = owner
        .bind_gateway_location(bind(&board, integration(), slack_channel("C01")))
        .await?
        .into_owned();
    assert_eq!(taken.board_id, board);
    let missing = owner
        .bind_gateway_location(api::BindGatewayLocationRequest {
            board_id: board.clone(),
            integration: buffa::MessageField::some(integration()),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::InvalidArgument);

    for client in [&observer, &anonymous] {
        let denied = client
            .bind_gateway_location(bind(&board, integration(), slack_channel("C02")))
            .await
            .unwrap_err();
        assert!(
            matches!(denied.code, ErrorCode::PermissionDenied | ErrorCode::Unauthenticated),
            "{denied:?}"
        );
        let denied = client.list_gateway_bindings(list(&board)).await.unwrap_err();
        assert!(
            matches!(denied.code, ErrorCode::PermissionDenied | ErrorCode::Unauthenticated),
            "{denied:?}"
        );
        let denied = client
            .unbind_gateway_location(unbind(&board, slack_channel("C01")))
            .await
            .unwrap_err();
        assert!(
            matches!(denied.code, ErrorCode::PermissionDenied | ErrorCode::Unauthenticated),
            "{denied:?}"
        );
    }
    assert_eq!(
        observer.list_gateway_bindings(list(&board)).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );

    let unbound = owner
        .unbind_gateway_location(unbind(&board, slack_channel("C01")))
        .await?
        .into_owned();
    assert!(unbound.was_bound);
    let again = owner
        .unbind_gateway_location(unbind(&board, slack_channel("C01")))
        .await?
        .into_owned();
    assert!(!again.was_bound);
    let listed = owner.list_gateway_bindings(list(&board)).await?.into_owned();
    assert_eq!(listed.entries.len(), 1);
    owner
        .bind_gateway_location(bind(&board, integration(), slack_channel("C01")))
        .await?;
    assert_eq!(
        owner
            .list_gateway_bindings(list(&board))
            .await?
            .into_owned()
            .entries
            .len(),
        2
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn operators_list_dismiss_and_replay_gateway_poison_records() -> Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let store = Store::open(broker.jetstream().await).await?;
    let domain_integration = GatewayIntegration::new("slack", "support")?;
    for delivery_id in ["Ev01", "Ev02"] {
        store
            .keep_gateway_poison_for_test(
                &domain_integration,
                GatewayPoisonDelivery {
                    delivery_id: delivery_id.into(),
                    subject: "slack-support.event.message".into(),
                    stream_sequence: 0,
                    headers: Vec::new(),
                    payload: b"hello".to_vec(),
                },
                "command 0: thread root is missing",
                Duration::from_secs(24 * 60 * 60),
            )
            .await?;
    }
    let gateway = Gateway {
        store,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let anonymous = board_client::connect(&endpoint, Protocol::Connect, None, None)?;
    let list = || api::ListGatewayPoisonRecordsRequest {
        source: "slack".into(),
        integration_id: "support".into(),
        ..Default::default()
    };

    assert_eq!(
        anonymous.list_gateway_poison_records(list()).await.unwrap_err().code,
        ErrorCode::Unauthenticated
    );
    let records = owner.list_gateway_poison_records(list()).await?.into_owned();
    let ids = records
        .entries
        .iter()
        .map(|record| record.delivery_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["Ev01", "Ev02"]);
    let first = &records.entries[0];
    assert_eq!(first.reason, "command 0: thread root is missing");
    assert!(first.replayable);
    assert!(first.recorded_at_ms > 0);

    let dismiss = |delivery_id: &str, recorded_at_ms: Option<u64>| api::DismissGatewayPoisonRecordRequest {
        source: "slack".into(),
        integration_id: "support".into(),
        delivery_id: delivery_id.into(),
        recorded_at_ms,
        ..Default::default()
    };
    assert_eq!(
        anonymous
            .dismiss_gateway_poison_record(dismiss("Ev01", None))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated
    );
    let stale = owner
        .dismiss_gateway_poison_record(dismiss("Ev01", Some(first.recorded_at_ms - 1)))
        .await
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::NotFound);
    let dismissed = owner
        .dismiss_gateway_poison_record(dismiss("Ev01", Some(first.recorded_at_ms)))
        .await?
        .into_owned();
    assert_eq!(dismissed.delivery_id, "Ev01");
    assert_eq!(dismissed.recorded_at_ms, first.recorded_at_ms);
    assert_eq!(
        owner
            .dismiss_gateway_poison_record(dismiss("Ev01", None))
            .await
            .unwrap_err()
            .code,
        ErrorCode::FailedPrecondition
    );
    assert_eq!(
        owner
            .dismiss_gateway_poison_record(dismiss("Ev09", None))
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );

    let replay = api::ReplayGatewayPoisonRecordRequest {
        source: "slack".into(),
        integration_id: "support".into(),
        delivery_id: "Ev02".into(),
        ..Default::default()
    };
    assert_eq!(
        anonymous
            .replay_gateway_poison_record(replay.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated
    );
    // No ingress consumes the integration in this server, so the replay has
    // nothing to run the delivery through.
    let unconsumed = owner.replay_gateway_poison_record(replay).await.unwrap_err();
    assert_eq!(unconsumed.code, ErrorCode::FailedPrecondition, "{unconsumed:?}");
    let records = owner.list_gateway_poison_records(list()).await?.into_owned();
    assert_eq!(records.entries.len(), 1);
    assert_eq!(records.entries[0].delivery_id, "Ev02");
    assert_eq!(records.entries[0].replay_attempts, 0);
    server.abort();
    Ok(())
}

/// Resolves group membership per Board, the way a directory backed by Board
/// grants does: a caller resolved without a Board carries no groups.
struct ReplayAuthority {
    owner: String,
    operator: String,
    outsider: String,
}

#[async_trait::async_trait]
impl Authority for ReplayAuthority {
    async fn caller(&self, _: &Store, board: &str, token: &str, profile: Option<&str>) -> Result<Caller, ConnectError> {
        let name = [
            ("owner", &self.owner),
            ("operator", &self.operator),
            ("outsider", &self.outsider),
        ]
        .into_iter()
        .find_map(|(name, credential)| (credential == token && profile.is_none()).then_some(name))
        .ok_or_else(|| ConnectError::new(ErrorCode::Unauthenticated, "test principal unavailable"))?;
        let groups = if name == "operator" && !board.is_empty() {
            BTreeSet::from(["ops".to_owned()])
        } else {
            BTreeSet::new()
        };
        Ok(Caller {
            access: AccessContext {
                github: None,
                principal: Principal::Person(name.to_owned().try_into().unwrap()),
                groups,
                role_cap: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
                delegated_cap: None,
            },
            profile_details: None,
            credential_until: None,
            can_create_board: name == "owner",
            profile: None,
        })
    }

    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        Ok(BTreeSet::new())
    }

    async fn assignment_identity(&self, _: &Store, _: &str, _: &str) -> Result<Option<Caller>, ConnectError> {
        Ok(None)
    }
}

struct ChannelTranslator;

#[async_trait::async_trait]
impl GatewayTranslator for ChannelTranslator {
    type Command = ();

    async fn translate(&self, _: &GatewayDelivery) -> Result<Vec<TranslatedCommand<()>>, GatewayFailure> {
        let location = ProviderLocation::slack_channel("T01", "C01").map_err(GatewayFailure::poison)?;
        Ok(vec![TranslatedCommand::new(location, ())])
    }
}

#[derive(Clone, Copy)]
enum ExecutorOutcome {
    Apply,
    Poison,
    /// The first command waits for the test to release it and then applies;
    /// every later one is poison.
    HoldFirst,
}

#[derive(Clone)]
struct ReplayExecutor {
    outcome: ExecutorOutcome,
    calls: Arc<AtomicUsize>,
    released: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl GatewayCommandExecutor<()> for ReplayExecutor {
    async fn execute(&self, _: (), _: GatewayCommandContext<'_>) -> Result<(), GatewayCommandError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let poison = || GatewayCommandError::poison(anyhow::anyhow!("thread root is missing"));
        match self.outcome {
            ExecutorOutcome::Apply => Ok(()),
            ExecutorOutcome::Poison => Err(poison()),
            ExecutorOutcome::HoldFirst if call == 0 => {
                while !self.released.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok(())
            }
            ExecutorOutcome::HoldFirst => Err(poison()),
        }
    }
}

struct ConnectorIdentity;

#[async_trait::async_trait]
impl GatewayIdentityResolver for ConnectorIdentity {
    async fn resolve(&self, _: &GatewayStreamBinding, _: &str) -> Result<Option<Caller>, GatewayFailure> {
        Ok(Some(Caller {
            access: AccessContext {
                github: None,
                principal: Principal::Workload("connector".to_owned().try_into().unwrap()),
                groups: BTreeSet::new(),
                role_cap: BTreeSet::from([Permission::Read, Permission::Post]),
                delegated_cap: None,
            },
            profile_details: None,
            credential_until: None,
            can_create_board: false,
            profile: None,
        }))
    }
}

/// A server whose store has one Board, managed through a group grant, with a
/// Slack channel bound to it, one open poison record `Ev01` for that
/// channel's integration, and a running ingress that consumes it.
struct ReplayFixture {
    _broker: common::Server,
    _ingress: GatewayIngressHandle,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    store: Store,
    auth: Arc<ReplayAuthority>,
    endpoint: String,
    calls: Arc<AtomicUsize>,
    released: Arc<AtomicBool>,
}

impl ReplayFixture {
    async fn start(outcome: ExecutorOutcome) -> Result<Self> {
        let broker = common::Server::start().await;
        let js = broker.jetstream().await;
        js.get_or_create_stream(async_nats::jetstream::stream::Config {
            name: "SLACK_support".into(),
            subjects: vec!["slack-support.>".into()],
            ..Default::default()
        })
        .await?;
        let store = Store::open(js).await?;
        let auth = Arc::new(ReplayAuthority {
            owner: Ulid::generate().to_string(),
            operator: Ulid::generate().to_string(),
            outsider: Ulid::generate().to_string(),
        });
        let gateway = Gateway {
            store: store.clone(),
            auth: auth.clone(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
        let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
        let board = format!("brd-{}", Ulid::generate().to_string().to_lowercase());
        owner
            .mutate_board(serde_json::from_value(
                serde_json::json!({"boardId":board,"createName":"Support"}),
            )?)
            .await?;
        owner
            .mutate_board(serde_json::from_value(serde_json::json!({"boardId":board,"grant":{
                "id":"operations","pattern":"*","grantee":{"group":"ops"},
                "permissions":["PERMISSION_READ","PERMISSION_POST","PERMISSION_MANAGE"]
            }}))?)
            .await?;
        let operator = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.operator), None)?;
        operator
            .bind_gateway_location(bind(&board, integration(), slack_channel("C01")))
            .await?;
        let domain_integration = GatewayIntegration::new("slack", "support")?;
        store
            .keep_gateway_poison_for_test(
                &domain_integration,
                GatewayPoisonDelivery {
                    delivery_id: "Ev01".into(),
                    subject: "slack-support.event.message".into(),
                    stream_sequence: 0,
                    headers: Vec::new(),
                    payload: b"hello".to_vec(),
                },
                "command 0: thread root is missing",
                Duration::from_secs(24 * 60 * 60),
            )
            .await?;
        let calls = Arc::new(AtomicUsize::new(0));
        let released = Arc::new(AtomicBool::new(false));
        let ingress = GatewayIngress::new(
            store.clone(),
            GatewayIngressConfig {
                bindings: vec![GatewayStreamBinding {
                    integration: domain_integration,
                    stream_name: "SLACK_support".into(),
                    subject_prefix: "slack-support".into(),
                    consumer_name: "board-slack-support".into(),
                    connector_workload_id: "connector".to_owned().try_into().unwrap(),
                    ack_wait: Duration::from_secs(5),
                    max_deliver: 3,
                    nak_delay: Duration::from_millis(100),
                    delivery_id_header: None,
                    poison_retention: DEFAULT_GATEWAY_POISON_RETENTION,
                }],
            },
            ChannelTranslator,
            ReplayExecutor {
                outcome,
                calls: calls.clone(),
                released: released.clone(),
            },
            ConnectorIdentity,
        )
        .start()
        .await?;
        Ok(Self {
            _broker: broker,
            _ingress: ingress,
            server,
            store,
            auth,
            endpoint,
            calls,
            released,
        })
    }

    fn client(&self, credential: &str) -> Result<board_client::BoardClient> {
        board_client::connect(&self.endpoint, Protocol::Connect, Some(credential), None)
    }

    async fn records(&self) -> Result<Vec<api::GatewayPoisonRecord>> {
        Ok(self
            .client(&self.auth.operator)?
            .list_gateway_poison_records(api::ListGatewayPoisonRecordsRequest {
                source: "slack".into(),
                integration_id: "support".into(),
                ..Default::default()
            })
            .await?
            .into_owned()
            .entries)
    }
}

impl Drop for ReplayFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn replay_ev01() -> api::ReplayGatewayPoisonRecordRequest {
    api::ReplayGatewayPoisonRecordRequest {
        source: "slack".into(),
        integration_id: "support".into(),
        delivery_id: "Ev01".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_board_manager_through_a_group_grant_replays_a_poison_record() -> Result<()> {
    let fixture = ReplayFixture::start(ExecutorOutcome::Apply).await?;
    let operator = fixture.client(&fixture.auth.operator)?;

    let replayed = operator.replay_gateway_poison_record(replay_ev01()).await?.into_owned();

    assert_eq!(replayed.delivery_id, "Ev01");
    assert!(replayed.succeeded);
    assert_eq!(replayed.reason, "");
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 1);
    assert!(fixture.records().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_failed_replay_reports_why_and_keeps_the_record_open() -> Result<()> {
    let fixture = ReplayFixture::start(ExecutorOutcome::Poison).await?;
    let operator = fixture.client(&fixture.auth.operator)?;

    let replayed = operator.replay_gateway_poison_record(replay_ev01()).await?.into_owned();

    assert!(!replayed.succeeded);
    assert!(
        replayed.reason.contains("replay 1") && replayed.reason.contains("thread root is missing"),
        "{}",
        replayed.reason
    );
    let records = fixture.records().await?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].replay_attempts, 1);
    assert_eq!(records[0].reason, replayed.reason);
    Ok(())
}

#[tokio::test]
async fn a_replay_overtaken_by_another_attempt_is_aborted() -> Result<()> {
    let fixture = ReplayFixture::start(ExecutorOutcome::HoldFirst).await?;
    let first = fixture.client(&fixture.auth.operator)?;
    let held = tokio::spawn(async move { first.replay_gateway_poison_record(replay_ev01()).await });
    tokio::time::timeout(Duration::from_secs(10), async {
        while fixture.calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;

    let overtaking = fixture
        .client(&fixture.auth.operator)?
        .replay_gateway_poison_record(replay_ev01())
        .await?
        .into_owned();
    assert!(!overtaking.succeeded);
    fixture.released.store(true, Ordering::SeqCst);
    let aborted = held.await?.unwrap_err();

    assert_eq!(aborted.code, ErrorCode::Aborted, "{aborted:?}");
    let records = fixture.records().await?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].replay_attempts, 1);
    Ok(())
}

#[tokio::test]
async fn a_replay_whose_recorded_event_is_gone_fails_its_precondition() -> Result<()> {
    let fixture = ReplayFixture::start(ExecutorOutcome::Apply).await?;
    fixture
        .store
        .forget_gateway_poison_event_for_test(&GatewayIntegration::new("slack", "support")?, "Ev01")
        .await?;

    let missing = fixture
        .client(&fixture.auth.operator)?
        .replay_gateway_poison_record(replay_ev01())
        .await
        .unwrap_err();

    assert_eq!(missing.code, ErrorCode::FailedPrecondition, "{missing:?}");
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.records().await?[0].replay_attempts, 0);
    Ok(())
}

#[tokio::test]
async fn a_replay_into_a_board_the_caller_cannot_manage_is_refused() -> Result<()> {
    let fixture = ReplayFixture::start(ExecutorOutcome::Apply).await?;

    let denied = fixture
        .client(&fixture.auth.outsider)?
        .replay_gateway_poison_record(replay_ev01())
        .await
        .unwrap_err();

    assert_eq!(denied.code, ErrorCode::PermissionDenied, "{denied:?}");
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.records().await?[0].replay_attempts, 0);
    Ok(())
}
