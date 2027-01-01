use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::gateway_ingress::{
    GatewayCommandContext, GatewayCommandError, GatewayCommandExecutor, GatewayDelivery, GatewayDeliveryId,
    GatewayFailure, GatewayIdentityResolver, GatewayIngress, GatewayIngressConfig, GatewayPoisonReplayOutcome,
    GatewayReplayOperator, GatewayStreamBinding, GatewayTranslator, TranslatedCommand, gateway_command_id,
    gateway_replay_command_id,
};
use anyhow::{Result, anyhow};
use async_nats::jetstream::consumer::{PullConsumer, pull};
use board_domain::board::{
    AccessContext, BoardAction, BoardCommand, ChannelPattern, Grant, Grantee, Permission, Principal,
};
use board_domain::gateway_ingress::{
    GatewayIngressError, GatewayIntegration, GatewayPoisonDelivery, MAX_RETAINED_POISON_PAYLOAD_BYTES,
    ProviderLocation, gateway_binding_stream_id,
};
use tokio::time::{sleep, timeout};
use trogon_decider_runtime::CommandId;
use trogonai_board_coordination_proto::gateway_ingress::state_v1::GatewayPoisonResolution;

use crate::access::Caller;
use crate::test_support::Server;

const BOARD: &str = "brd_01jd0000000000000000000001";
const OTHER_BOARD: &str = "brd_01jd0000000000000000000002";

fn manager() -> Caller {
    Caller {
        credential_until: None,
        access: AccessContext {
            github: None,
            principal: Principal::Person("admin".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
        can_create_board: true,
        profile: None,
        profile_details: None,
    }
}

/// An operator whose caller is the same on every Board.
struct Operator(Caller);

#[async_trait::async_trait]
impl GatewayReplayOperator for Operator {
    fn tenant_caller(&self) -> &Caller {
        &self.0
    }

    async fn board_caller(&self, _board: &str) -> Result<Option<Caller>> {
        Ok(Some(self.0.clone()))
    }
}

fn unprivileged() -> Caller {
    Caller {
        access: AccessContext {
            principal: Principal::Person("reader".to_owned().try_into().unwrap()),
            role_cap: [Permission::Read, Permission::Post].into(),
            ..manager().access
        },
        ..manager()
    }
}

async fn create_board(store: &crate::Store, board: &str) -> Result<()> {
    store
        .board(&BoardCommand {
            board_id: board.into(),
            action: BoardAction::Create {
                name: "Operations".into(),
            },
        })
        .await?;
    store
        .board(&BoardCommand {
            board_id: board.into(),
            action: BoardAction::Grant(Grant {
                id: "gateway-admin".into(),
                pattern: ChannelPattern::Everywhere,
                grantee: Grantee::Individual(Principal::Person("admin".to_owned().try_into().unwrap())),
                permissions: [Permission::Read, Permission::Post, Permission::Manage].into(),
            }),
        })
        .await?;
    Ok(())
}

fn integration() -> GatewayIntegration {
    GatewayIntegration::new("slack", "support").unwrap()
}

fn location() -> ProviderLocation {
    ProviderLocation::slack_channel("T01", "C01").unwrap()
}

fn binding_config() -> GatewayStreamBinding {
    GatewayStreamBinding {
        integration: integration(),
        stream_name: "SLACK_support".into(),
        subject_prefix: "slack-support".into(),
        consumer_name: "board-slack-support".into(),
        connector_workload_id: "connector".to_owned().try_into().unwrap(),
        ack_wait: Duration::from_secs(5),
        max_deliver: 3,
        nak_delay: Duration::from_millis(100),
        delivery_id_header: None,
        poison_retention: crate::gateway_ingress::DEFAULT_GATEWAY_POISON_RETENTION,
    }
}

#[derive(Clone)]
struct TestIdentity {
    caller: Caller,
}

#[async_trait::async_trait]
impl GatewayIdentityResolver for TestIdentity {
    async fn resolve(&self, _binding: &GatewayStreamBinding, _board: &str) -> Result<Option<Caller>, GatewayFailure> {
        Ok(Some(self.caller.clone()))
    }
}

#[derive(Clone, Copy)]
enum TranslationMode {
    Command,
    Poison,
}

#[derive(Clone)]
struct TestTranslator {
    mode: TranslationMode,
}

#[derive(Clone, Debug)]
struct TestCommand;

#[async_trait::async_trait]
impl GatewayTranslator for TestTranslator {
    type Command = TestCommand;

    async fn translate(
        &self,
        _delivery: &GatewayDelivery,
    ) -> Result<Vec<TranslatedCommand<Self::Command>>, GatewayFailure> {
        match self.mode {
            TranslationMode::Command => Ok(vec![TranslatedCommand::new(location(), TestCommand)]),
            TranslationMode::Poison => Err(GatewayFailure::poison(anyhow!("malformed provider payload"))),
        }
    }
}

#[derive(Clone, Default)]
struct ExecutorState {
    calls: Vec<(GatewayDeliveryId, CommandId)>,
    retry_next: bool,
    poison_all: bool,
}

#[derive(Clone, Default)]
struct TestExecutor {
    state: Arc<Mutex<ExecutorState>>,
}

#[async_trait::async_trait]
impl GatewayCommandExecutor<TestCommand> for TestExecutor {
    async fn execute(
        &self,
        _command: TestCommand,
        context: GatewayCommandContext<'_>,
    ) -> Result<(), GatewayCommandError> {
        let mut state = self.state.lock().unwrap();
        state.calls.push((context.delivery_id.clone(), context.command_id));
        if state.retry_next {
            state.retry_next = false;
            return Err(GatewayCommandError::retry(anyhow!("transient")));
        }
        if state.poison_all {
            return Err(GatewayCommandError::poison(anyhow!("thread root is missing")));
        }
        Ok(())
    }
}

async fn wait_for(mut condition: impl FnMut() -> bool) -> Result<()> {
    timeout(Duration::from_secs(10), async {
        while !condition() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    Ok(())
}

async fn wait_for_async<F, Fut>(mut condition: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    timeout(Duration::from_secs(10), async {
        while !condition().await {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    Ok(())
}

async fn publish(js: &async_nats::jetstream::Context, delivery_id: &str, body: &[u8]) -> Result<()> {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(async_nats::header::NATS_MESSAGE_ID, delivery_id);
    js.publish_with_headers("slack-support.event.message", headers, body.to_vec().into())
        .await?
        .await?;
    Ok(())
}

#[tokio::test]
async fn binding_commands_are_event_sourced_and_authorized() -> Result<()> {
    let broker = Server::start().await;
    let store = crate::Store::open(broker.jetstream().await).await?;
    create_board(&store, BOARD).await?;
    create_board(&store, OTHER_BOARD).await?;
    let integration = integration();
    let location = location();

    assert!(
        store
            .bind_gateway_location(&unprivileged(), integration.clone(), location.clone(), BOARD)
            .await
            .is_err()
    );

    let binding = store
        .bind_gateway_location(&manager(), integration.clone(), location.clone(), BOARD)
        .await?;
    assert_eq!(binding.board_id(), BOARD);
    assert_eq!(
        store
            .gateway_binding(&integration, &location)
            .await?
            .unwrap()
            .board_id(),
        BOARD
    );
    assert!(
        store
            .unbind_gateway_location(&manager(), &integration, &location, BOARD)
            .await?
    );
    assert!(store.gateway_binding(&integration, &location).await?.is_none());
    assert!(
        !store
            .unbind_gateway_location(&manager(), &integration, &location, BOARD)
            .await?
    );

    let rebound = store
        .bind_gateway_location(&manager(), integration.clone(), location.clone(), OTHER_BOARD)
        .await?;
    assert_eq!(rebound.board_id(), OTHER_BOARD);
    Ok(())
}

#[tokio::test]
async fn redelivery_uses_the_same_command_id_and_poison_does_not_stall_the_consumer() -> Result<()> {
    let broker = Server::start().await;
    let js = broker.jetstream().await;
    js.get_or_create_stream(async_nats::jetstream::stream::Config {
        name: "SLACK_support".into(),
        subjects: vec!["slack-support.>".into()],
        ..Default::default()
    })
    .await?;
    let store = crate::Store::open(js.clone()).await?;
    create_board(&store, BOARD).await?;
    store
        .bind_gateway_location(&manager(), integration(), location(), BOARD)
        .await?;
    let executor = TestExecutor {
        state: Arc::new(Mutex::new(ExecutorState {
            retry_next: true,
            ..ExecutorState::default()
        })),
    };
    let state = executor.state.clone();
    let ingress = GatewayIngress::new(
        store.clone(),
        GatewayIngressConfig {
            bindings: vec![binding_config()],
        },
        TestTranslator {
            mode: TranslationMode::Command,
        },
        executor,
        TestIdentity { caller: manager() },
    )
    .start()
    .await?;

    publish(&js, "EvRetry", b"hello").await?;
    wait_for(|| state.lock().unwrap().calls.len() >= 2).await?;
    let calls = state.lock().unwrap().calls.clone();
    assert_eq!(calls[0].0, calls[1].0);
    assert_eq!(calls[0].1, calls[1].1);
    assert_eq!(calls[0].1, gateway_command_id(&integration(), &calls[0].0, 0));
    let stream = js.get_stream("SLACK_support").await?;
    let consumer: PullConsumer = stream
        .get_consumer::<pull::Config>("board-slack-support")
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    assert_eq!(consumer.get_info().await?.num_ack_pending, 0);
    ingress.shutdown().await?;

    let executor = TestExecutor::default();
    let state = executor.state.clone();
    let ingress = GatewayIngress::new(
        store.clone(),
        GatewayIngressConfig {
            bindings: vec![binding_config()],
        },
        TestTranslator {
            mode: TranslationMode::Poison,
        },
        executor,
        TestIdentity { caller: manager() },
    )
    .start()
    .await?;
    publish(&js, "EvPoison", b"bad").await?;
    wait_for_async(|| async {
        !store
            .gateway_poison_records(&integration())
            .await
            .unwrap_or_default()
            .is_empty()
    })
    .await?;
    let records = store.gateway_poison_records(&integration()).await?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].delivery_id, "EvPoison");
    assert!(records[0].reason.contains("malformed"));
    assert!(state.lock().unwrap().calls.is_empty());
    ingress.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_binding_stream_id_is_deterministic_for_the_same_location() -> Result<()> {
    let broker = Server::start().await;
    let js = broker.jetstream().await;
    js.get_or_create_stream(async_nats::jetstream::stream::Config {
        name: "SLACK_support".into(),
        subjects: vec!["slack-support.>".into()],
        ..Default::default()
    })
    .await?;
    let store = crate::Store::open(js.clone()).await?;
    create_board(&store, BOARD).await?;
    store
        .bind_gateway_location(&manager(), integration(), location(), BOARD)
        .await?;
    let stream_id = gateway_binding_stream_id(&integration(), &location());
    let subject = format!("trogonai.board.v1.events.tenant.gateway_ingress.{stream_id}");
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let raw = stream.get_last_raw_message_by_subject(&subject).await?;
    assert_eq!(raw.subject.as_str(), subject);
    assert_eq!(raw.headers.get("Nats-Msg-Id").unwrap().as_str().len(), 36);
    Ok(())
}

#[test]
fn command_ids_are_stable_and_domain_separated() {
    let integration = integration();
    let delivery = GatewayDeliveryId::new("Ev01").unwrap();
    assert_eq!(
        gateway_command_id(&integration, &delivery, 0),
        gateway_command_id(&integration, &delivery, 0)
    );
    assert_ne!(
        gateway_command_id(&integration, &delivery, 0),
        gateway_command_id(&integration, &delivery, 1)
    );
}

#[tokio::test]
async fn start_rejects_a_durable_consumer_that_allows_parallel_deliveries() -> Result<()> {
    let broker = Server::start().await;
    let js = broker.jetstream().await;
    let stream = js
        .get_or_create_stream(async_nats::jetstream::stream::Config {
            name: "SLACK_support".into(),
            subjects: vec!["slack-support.>".into()],
            ..Default::default()
        })
        .await?;
    let binding = binding_config();
    stream
        .create_consumer(pull::Config {
            durable_name: Some(binding.consumer_name.clone()),
            filter_subject: binding.subject_filter(),
            ack_policy: async_nats::jetstream::consumer::AckPolicy::Explicit,
            max_ack_pending: 5,
            ..Default::default()
        })
        .await
        .map_err(|error| anyhow!(error.to_string()))?;
    let store = crate::Store::open(js.clone()).await?;
    let started = GatewayIngress::new(
        store,
        GatewayIngressConfig {
            bindings: vec![binding],
        },
        TestTranslator {
            mode: TranslationMode::Command,
        },
        TestExecutor::default(),
        TestIdentity { caller: manager() },
    )
    .start()
    .await;
    let error = match started {
        Ok(_) => return Err(anyhow!("a consumer with parallel deliveries must be rejected")),
        Err(error) => error,
    };
    assert!(error.to_string().contains("exactly one pending delivery"), "{error}");
    Ok(())
}

/// A caller with the tenant management role but no Board grant.
fn tenant_manager_without_board_grant() -> Caller {
    Caller {
        access: AccessContext {
            principal: Principal::Person("operator".to_owned().try_into().unwrap()),
            ..manager().access
        },
        ..manager()
    }
}

fn poison_delivery(delivery_id: &str, payload: &[u8], stream_sequence: u64) -> GatewayPoisonDelivery {
    GatewayPoisonDelivery {
        delivery_id: delivery_id.into(),
        subject: "slack-support.event.message".into(),
        stream_sequence,
        headers: vec![("Nats-Msg-Id".into(), delivery_id.into())],
        payload: payload.to_vec(),
    }
}

async fn record(store: &crate::Store, delivery_id: &str, retention: Duration) -> Result<()> {
    store
        .record_gateway_poison(
            &integration(),
            poison_delivery(delivery_id, b"hello", 0),
            "command 0: thread root is missing",
            retention,
        )
        .await
}

async fn poison_store() -> Result<(Server, async_nats::jetstream::Context, crate::Store)> {
    let broker = Server::start().await;
    let js = broker.jetstream().await;
    js.get_or_create_stream(async_nats::jetstream::stream::Config {
        name: "SLACK_support".into(),
        subjects: vec!["slack-support.>".into()],
        ..Default::default()
    })
    .await?;
    let store = crate::Store::open(js.clone()).await?;
    create_board(&store, BOARD).await?;
    store
        .bind_gateway_location(&manager(), integration(), location(), BOARD)
        .await?;
    Ok((broker, js, store))
}

fn ingress(store: &crate::Store, executor: TestExecutor) -> GatewayIngress<TestTranslator, TestExecutor, TestIdentity> {
    GatewayIngress::new(
        store.clone(),
        GatewayIngressConfig {
            bindings: vec![binding_config()],
        },
        TestTranslator {
            mode: TranslationMode::Command,
        },
        executor,
        TestIdentity { caller: manager() },
    )
}

fn is_denied(error: &anyhow::Error) -> bool {
    error.downcast_ref::<crate::access::AccessError>().is_some()
}

#[tokio::test]
async fn poison_operations_are_denied_without_management_authority() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_secs(60)).await?;
    let executor = TestExecutor::default();
    let calls = executor.state.clone();
    let replayer = ingress(&store, executor).replayer();

    let listed = store.list_gateway_poison(&unprivileged(), &integration()).await;
    assert!(listed.as_ref().is_err_and(is_denied), "{listed:?}");
    let dismissed = store
        .dismiss_gateway_poison(&unprivileged(), &integration(), "Ev01", None)
        .await;
    assert!(dismissed.as_ref().is_err_and(is_denied), "{dismissed:?}");
    let replayed = replayer
        .replay(&Operator(unprivileged()), &integration(), "Ev01", None)
        .await;
    assert!(replayed.as_ref().is_err_and(is_denied), "{replayed:?}");
    let replayed = replayer
        .replay(
            &Operator(tenant_manager_without_board_grant()),
            &integration(),
            "Ev01",
            None,
        )
        .await;
    assert!(replayed.as_ref().is_err_and(is_denied), "{replayed:?}");

    assert!(calls.lock().unwrap().calls.is_empty());
    let records = store.list_gateway_poison(&manager(), &integration()).await?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].replay_attempts, 0);
    Ok(())
}

#[tokio::test]
async fn list_leaves_out_resolved_and_expired_records_and_the_sweep_prunes_them() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "EvOpen", Duration::from_secs(60)).await?;
    record(&store, "EvDismissed", Duration::from_secs(60)).await?;
    store
        .dismiss_gateway_poison(&manager(), &integration(), "EvDismissed", None)
        .await?;
    record(&store, "EvExpired", Duration::from_millis(1)).await?;
    sleep(Duration::from_millis(20)).await;

    let listed = store.list_gateway_poison(&manager(), &integration()).await?;
    let ids = listed
        .iter()
        .map(|record| record.delivery_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["EvOpen"]);

    assert!(store.expire_gateway_poison(&integration()).await?);
    assert!(!store.expire_gateway_poison(&integration()).await?);
    let kept = store.gateway_poison_records(&integration()).await?;
    assert_eq!(kept.len(), 2);
    assert!(kept.iter().all(|record| record.delivery_id != "EvExpired"));
    Ok(())
}

#[tokio::test]
async fn dismiss_resolves_an_open_record_once() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_secs(60)).await?;
    let listed = store.list_gateway_poison(&manager(), &integration()).await?;

    let dismissed = store
        .dismiss_gateway_poison(&manager(), &integration(), "Ev01", None)
        .await?;

    assert_eq!(dismissed, listed[0].recorded_at_ms);
    assert!(store.list_gateway_poison(&manager(), &integration()).await?.is_empty());
    let records = store.gateway_poison_records(&integration()).await?;
    assert_eq!(
        records[0].resolution.as_known(),
        Some(GatewayPoisonResolution::GATEWAY_POISON_RESOLUTION_DISMISSED)
    );
    let again = store
        .dismiss_gateway_poison(&manager(), &integration(), "Ev01", None)
        .await;
    assert!(matches!(
        again
            .as_ref()
            .map_err(|error| error.downcast_ref::<GatewayIngressError>()),
        Err(Some(GatewayIngressError::AlreadyResolved))
    ));
    Ok(())
}

#[tokio::test]
async fn a_successful_replay_runs_the_delivery_under_a_replay_command_id_and_resolves_it() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_secs(60)).await?;
    let executor = TestExecutor::default();
    let calls = executor.state.clone();
    let replayer = ingress(&store, executor).replayer();

    let outcome = replayer
        .replay(&Operator(manager()), &integration(), "Ev01", None)
        .await?;

    assert_eq!(outcome, GatewayPoisonReplayOutcome::Succeeded);
    let delivery = GatewayDeliveryId::new("Ev01")?;
    let calls = calls.lock().unwrap().calls.clone();
    let records = store.gateway_poison_records(&integration()).await?;
    let recorded_at_ms = records[0].recorded_at_ms;
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].1,
        gateway_replay_command_id(&integration(), &delivery, recorded_at_ms, 1, 0)
    );
    assert_ne!(calls[0].1, gateway_command_id(&integration(), &delivery, 0));
    assert!(store.list_gateway_poison(&manager(), &integration()).await?.is_empty());
    assert_eq!(
        records[0].resolution.as_known(),
        Some(GatewayPoisonResolution::GATEWAY_POISON_RESOLUTION_REPLAYED)
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_replay_keeps_the_record_open_and_the_next_attempt_gets_new_ids() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_secs(60)).await?;
    let executor = TestExecutor {
        state: Arc::new(Mutex::new(ExecutorState {
            poison_all: true,
            ..ExecutorState::default()
        })),
    };
    let state = executor.state.clone();
    let replayer = ingress(&store, executor).replayer();

    let outcome = replayer
        .replay(&Operator(manager()), &integration(), "Ev01", None)
        .await?;

    assert!(matches!(
        &outcome,
        GatewayPoisonReplayOutcome::Failed { reason } if reason.contains("replay 1") && reason.contains("thread root")
    ));
    let listed = store.list_gateway_poison(&manager(), &integration()).await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].replay_attempts, 1);
    assert!(listed[0].reason.starts_with("replay 1"));
    let recorded_at_ms = listed[0].recorded_at_ms;

    state.lock().unwrap().poison_all = false;
    let outcome = replayer
        .replay(&Operator(manager()), &integration(), "Ev01", None)
        .await?;
    assert_eq!(outcome, GatewayPoisonReplayOutcome::Succeeded);
    let delivery = GatewayDeliveryId::new("Ev01")?;
    let calls = state.lock().unwrap().calls.clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].1,
        gateway_replay_command_id(&integration(), &delivery, recorded_at_ms, 1, 0)
    );
    assert_eq!(
        calls[1].1,
        gateway_replay_command_id(&integration(), &delivery, recorded_at_ms, 2, 0)
    );
    assert!(store.list_gateway_poison(&manager(), &integration()).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn replay_reads_an_oversized_body_back_from_the_gateway_stream() -> Result<()> {
    let (_broker, js, store) = poison_store().await?;
    let body = vec![b'a'; MAX_RETAINED_POISON_PAYLOAD_BYTES + 1];
    let sequence = js
        .publish("slack-support.event.message", body.clone().into())
        .await?
        .await?
        .sequence;
    store
        .record_gateway_poison(
            &integration(),
            poison_delivery("EvLarge", &body, sequence),
            "retry exhausted",
            Duration::from_secs(60),
        )
        .await?;
    let records = store.gateway_poison_records(&integration()).await?;
    assert!(!records[0].payload_retained);
    let executor = TestExecutor::default();
    let calls = executor.state.clone();
    let replayer = ingress(&store, executor).replayer();

    let outcome = replayer
        .replay(&Operator(manager()), &integration(), "EvLarge", None)
        .await?;

    assert_eq!(outcome, GatewayPoisonReplayOutcome::Succeeded);
    assert_eq!(calls.lock().unwrap().calls.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_replay_to_an_unbound_location_fails_and_stays_replayable_once_bound() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_secs(60)).await?;
    store
        .unbind_gateway_location(&manager(), &integration(), &location(), BOARD)
        .await?;
    let executor = TestExecutor::default();
    let calls = executor.state.clone();
    let replayer = ingress(&store, executor).replayer();

    let outcome = replayer
        .replay(&Operator(manager()), &integration(), "Ev01", None)
        .await?;

    assert!(
        matches!(
            &outcome,
            GatewayPoisonReplayOutcome::Failed { reason }
                if reason.contains("replay 1") && reason.contains("no Board binding for slack channel T01/C01")
        ),
        "{outcome:?}"
    );
    assert!(calls.lock().unwrap().calls.is_empty());
    let listed = store.list_gateway_poison(&manager(), &integration()).await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].replay_attempts, 1);

    create_board(&store, OTHER_BOARD).await?;
    store
        .bind_gateway_location(&manager(), integration(), location(), OTHER_BOARD)
        .await?;
    let outcome = replayer
        .replay(&Operator(manager()), &integration(), "Ev01", None)
        .await?;
    assert_eq!(outcome, GatewayPoisonReplayOutcome::Succeeded);
    assert_eq!(calls.lock().unwrap().calls.len(), 1);
    assert!(store.list_gateway_poison(&manager(), &integration()).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_body_that_can_no_longer_be_read_back_settles_as_a_failed_attempt() -> Result<()> {
    let (_broker, js, store) = poison_store().await?;
    let body = vec![b'a'; MAX_RETAINED_POISON_PAYLOAD_BYTES + 1];
    let other = vec![b'b'; MAX_RETAINED_POISON_PAYLOAD_BYTES + 1];
    let sequence = js
        .publish("slack-support.event.message", other.into())
        .await?
        .await?
        .sequence;
    for (delivery_id, stream_sequence) in [("EvChanged", sequence), ("EvGone", sequence + 100)] {
        store
            .record_gateway_poison(
                &integration(),
                poison_delivery(delivery_id, &body, stream_sequence),
                "retry exhausted",
                Duration::from_secs(60),
            )
            .await?;
    }
    let executor = TestExecutor::default();
    let calls = executor.state.clone();
    let replayer = ingress(&store, executor).replayer();

    let changed = replayer
        .replay(&Operator(manager()), &integration(), "EvChanged", None)
        .await?;
    let gone = replayer
        .replay(&Operator(manager()), &integration(), "EvGone", None)
        .await?;

    assert!(
        matches!(&changed, GatewayPoisonReplayOutcome::Failed { reason } if reason.contains("recorded digest")),
        "{changed:?}"
    );
    assert!(
        matches!(&gone, GatewayPoisonReplayOutcome::Failed { reason } if reason.contains("no longer holds")),
        "{gone:?}"
    );
    assert!(calls.lock().unwrap().calls.is_empty());
    let listed = store.list_gateway_poison(&manager(), &integration()).await?;
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|record| record.replay_attempts == 1));
    Ok(())
}

#[tokio::test]
async fn a_record_notes_where_its_event_is_and_replay_reads_it_from_there() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_secs(60)).await?;
    record(&store, "Ev02", Duration::from_secs(60)).await?;

    let records = store.gateway_poison_records(&integration()).await?;
    let sequences = records
        .iter()
        .map(|record| record.recorded_event_sequence)
        .collect::<Vec<_>>();
    assert!(sequences.iter().all(|sequence| *sequence != 0), "{sequences:?}");
    assert_ne!(sequences[0], sequences[1]);
    let stream_id = board_domain::gateway_ingress::gateway_poison_stream_id(&integration());
    for record in &records {
        let kept = store
            .gateway_poison_event_at(&stream_id, record.recorded_event_sequence)
            .await?
            .expect("the noted position holds the recording event");
        assert_eq!(kept.delivery_id, record.delivery_id);
        assert_eq!(kept.recorded_at_ms, record.recorded_at_ms);
    }
    let unrelated = store
        .gateway_poison_event_at("poison-unrelated", records[0].recorded_event_sequence)
        .await?;
    assert!(unrelated.is_none());

    let replayer = ingress(&store, TestExecutor::default()).replayer();
    let outcome = replayer
        .replay(&Operator(manager()), &integration(), "Ev02", None)
        .await?;
    assert_eq!(outcome, GatewayPoisonReplayOutcome::Succeeded);
    Ok(())
}

#[tokio::test]
async fn a_delivery_recorded_again_after_expiry_can_be_dismissed_again() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_millis(300)).await?;
    store
        .dismiss_gateway_poison(&manager(), &integration(), "Ev01", None)
        .await?;
    sleep(Duration::from_millis(350)).await;

    record(&store, "Ev01", Duration::from_secs(60)).await?;
    let listed = store.list_gateway_poison(&manager(), &integration()).await?;
    assert_eq!(listed.len(), 1, "the delivery is recorded again");
    store
        .dismiss_gateway_poison(&manager(), &integration(), "Ev01", None)
        .await?;

    assert!(store.list_gateway_poison(&manager(), &integration()).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_delivery_recorded_again_after_expiry_replays_under_new_command_ids() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_millis(300)).await?;
    let executor = TestExecutor {
        state: Arc::new(Mutex::new(ExecutorState {
            poison_all: true,
            ..ExecutorState::default()
        })),
    };
    let state = executor.state.clone();
    let replayer = ingress(&store, executor).replayer();
    let outcome = replayer
        .replay(&Operator(manager()), &integration(), "Ev01", None)
        .await?;
    assert!(matches!(outcome, GatewayPoisonReplayOutcome::Failed { .. }));
    sleep(Duration::from_millis(350)).await;

    record(&store, "Ev01", Duration::from_secs(60)).await?;
    state.lock().unwrap().poison_all = false;
    let outcome = replayer
        .replay(&Operator(manager()), &integration(), "Ev01", None)
        .await?;

    assert_eq!(outcome, GatewayPoisonReplayOutcome::Succeeded);
    let calls = state.lock().unwrap().calls.clone();
    assert_eq!(calls.len(), 2);
    assert_ne!(
        calls[0].1, calls[1].1,
        "the first attempt on the new record must not reuse the ids of the expired record's first attempt"
    );
    Ok(())
}

fn gateway_error(result: &Result<impl std::fmt::Debug>) -> Option<&GatewayIngressError> {
    result
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<GatewayIngressError>())
}

#[tokio::test]
async fn bindings_are_listed_per_board_and_follow_unbind_and_rebind() -> Result<()> {
    let broker = Server::start().await;
    let store = crate::Store::open(broker.jetstream().await).await?;
    create_board(&store, BOARD).await?;
    create_board(&store, OTHER_BOARD).await?;
    let integration = integration();
    let github = GatewayIntegration::new("github", "app")?;
    let channel = location();
    let repository = ProviderLocation::github_repository(42)?;
    let elsewhere = ProviderLocation::slack_channel("T01", "C02")?;
    store
        .bind_gateway_location(&manager(), integration.clone(), channel.clone(), BOARD)
        .await?;
    store
        .bind_gateway_location(&manager(), github.clone(), repository.clone(), BOARD)
        .await?;
    store
        .bind_gateway_location(&manager(), integration.clone(), elsewhere.clone(), OTHER_BOARD)
        .await?;
    record(&store, "Ev01", Duration::from_secs(60)).await?;

    let listed = store.list_gateway_bindings(&manager(), BOARD).await?;
    let pairs = listed
        .iter()
        .map(|binding| (binding.integration().clone(), binding.location().clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        pairs,
        [
            (github.clone(), repository.clone()),
            (integration.clone(), channel.clone())
        ]
    );
    assert!(listed.iter().all(|binding| binding.board_id() == BOARD));

    let wrong = store
        .unbind_gateway_location(&manager(), &integration, &elsewhere, BOARD)
        .await;
    assert_eq!(gateway_error(&wrong), Some(&GatewayIngressError::WrongBoard));
    assert!(
        store
            .unbind_gateway_location(&manager(), &github, &repository, BOARD)
            .await?
    );
    let listed = store.list_gateway_bindings(&manager(), BOARD).await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].location(), &channel);

    // An operator may undo an unbind right away.
    store
        .bind_gateway_location(&manager(), github.clone(), repository.clone(), BOARD)
        .await?;
    assert_eq!(store.list_gateway_bindings(&manager(), BOARD).await?.len(), 2);
    assert!(
        store
            .unbind_gateway_location(&manager(), &github, &repository, BOARD)
            .await?
    );
    assert_eq!(store.list_gateway_bindings(&manager(), BOARD).await?.len(), 1);
    assert_eq!(store.gateway_binding(&github, &repository).await?, None);
    Ok(())
}

fn binding_subject(stream_id: &str) -> String {
    let scope =
        trogon_decider_nats::SubjectScope::new(board_domain::gateway_ingress::GATEWAY_INGRESS_SUBJECT_SCOPE).unwrap();
    format!("{}{stream_id}", scope.as_prefix())
}

#[tokio::test]
async fn a_binding_whose_events_retention_purged_behind_a_snapshot_is_still_listed() -> Result<()> {
    let broker = Server::start().await;
    let js = broker.jetstream().await;
    let store = crate::Store::open(js.clone()).await?;
    create_board(&store, BOARD).await?;
    store
        .bind_gateway_location(&manager(), integration(), location(), BOARD)
        .await?;
    store
        .purge_gateway_binding_events_for_test(&integration(), &location())
        .await?;

    let listed = store.list_gateway_bindings(&manager(), BOARD).await?;

    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].location(), &location());
    assert_eq!(
        store.gateway_binding(&integration(), &location()).await?,
        listed.first().cloned()
    );
    Ok(())
}

#[tokio::test]
async fn a_binding_stream_that_does_not_decode_is_left_out_of_the_listing() -> Result<()> {
    let broker = Server::start().await;
    let js = broker.jetstream().await;
    let store = crate::Store::open(js.clone()).await?;
    create_board(&store, BOARD).await?;
    store
        .bind_gateway_location(&manager(), integration(), location(), BOARD)
        .await?;
    let bound = board_domain::gateway_ingress::gateway_binding_stream_id(&integration(), &location());
    let events = js.get_stream("BOARD_EVENTS").await?;
    let kept = events.get_last_raw_message_by_subject(&binding_subject(&bound)).await?;
    let elsewhere = ProviderLocation::slack_channel("T01", "C09")?;
    let broken = board_domain::gateway_ingress::gateway_binding_stream_id(&integration(), &elsewhere);
    let event_type = kept
        .headers
        .get(trogon_decider_nats::TROGON_EVENT_TYPE)
        .unwrap()
        .clone();
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(trogon_decider_nats::TROGON_EVENT_TYPE, event_type);
    headers.insert(
        async_nats::header::NATS_MESSAGE_ID,
        uuid::Uuid::now_v7().to_string().as_str(),
    );
    js.publish_with_headers(binding_subject(&broken), headers, "not a binding event".into())
        .await?
        .await?;

    let listed = store.list_gateway_bindings(&manager(), BOARD).await?;

    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].location(), &location());
    Ok(())
}

#[tokio::test]
async fn binding_operations_are_denied_without_board_management_authority() -> Result<()> {
    let broker = Server::start().await;
    let store = crate::Store::open(broker.jetstream().await).await?;
    create_board(&store, BOARD).await?;
    store
        .bind_gateway_location(&manager(), integration(), location(), BOARD)
        .await?;

    for caller in [unprivileged(), tenant_manager_without_board_grant()] {
        let listed = store.list_gateway_bindings(&caller, BOARD).await;
        assert!(listed.as_ref().is_err_and(is_denied), "{listed:?}");
        let other = ProviderLocation::slack_channel("T01", "C09")?;
        let bound = store.bind_gateway_location(&caller, integration(), other, BOARD).await;
        assert!(bound.as_ref().is_err_and(is_denied), "{bound:?}");
        let unbound = store
            .unbind_gateway_location(&caller, &integration(), &location(), BOARD)
            .await;
        assert!(unbound.as_ref().is_err_and(is_denied), "{unbound:?}");
    }
    assert_eq!(store.list_gateway_bindings(&manager(), BOARD).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_action_naming_an_earlier_record_of_a_delivery_is_refused() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_secs(60)).await?;
    let listed = store.list_gateway_poison(&manager(), &integration()).await?;
    let stale = listed[0].recorded_at_ms - 1;

    let dismissed = store
        .dismiss_gateway_poison(&manager(), &integration(), "Ev01", Some(stale))
        .await;
    assert_eq!(gateway_error(&dismissed), Some(&GatewayIngressError::NotRecorded));
    let replayer = ingress(&store, TestExecutor::default()).replayer();
    let replayed = replayer
        .replay(&Operator(manager()), &integration(), "Ev01", Some(stale))
        .await;
    assert_eq!(gateway_error(&replayed), Some(&GatewayIngressError::NotRecorded));
    assert_eq!(store.list_gateway_poison(&manager(), &integration()).await?.len(), 1);

    store
        .dismiss_gateway_poison(&manager(), &integration(), "Ev01", Some(listed[0].recorded_at_ms))
        .await?;
    assert!(store.list_gateway_poison(&manager(), &integration()).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_replay_whose_recorded_event_is_gone_reports_it_missing() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_secs(60)).await?;
    // Retention truncates the recording event once a snapshot covers it, so
    // the record survives in the snapshot while its event is gone.
    store
        .forget_gateway_poison_event_for_test(&integration(), "Ev01")
        .await?;
    let executor = TestExecutor::default();
    let calls = executor.state.clone();
    let replayer = ingress(&store, executor).replayer();

    let replayed = replayer
        .replay(&Operator(manager()), &integration(), "Ev01", None)
        .await;

    assert_eq!(
        gateway_error(&replayed),
        Some(&GatewayIngressError::RecordedEventMissing)
    );
    assert!(calls.lock().unwrap().calls.is_empty());
    let listed = store.list_gateway_poison(&manager(), &integration()).await?;
    assert_eq!(listed[0].replay_attempts, 0);
    Ok(())
}

#[tokio::test]
async fn the_store_replays_through_the_running_ingress_of_the_integration() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_secs(60)).await?;

    let unconsumed = store
        .replay_gateway_poison(&Operator(manager()), &integration(), "Ev01", None)
        .await;
    assert!(
        unconsumed.as_ref().is_err_and(|error| error
            .downcast_ref::<crate::gateway_ingress::GatewayIntegrationNotConsumedError>()
            .is_some()),
        "{unconsumed:?}"
    );
    let denied = store
        .replay_gateway_poison(&Operator(unprivileged()), &integration(), "Ev01", None)
        .await;
    assert!(denied.as_ref().is_err_and(is_denied), "{denied:?}");

    let executor = TestExecutor::default();
    let calls = executor.state.clone();
    let handle = ingress(&store, executor).start().await?;
    let outcome = store
        .replay_gateway_poison(&Operator(manager()), &integration(), "Ev01", None)
        .await?;
    assert_eq!(outcome, GatewayPoisonReplayOutcome::Succeeded);
    assert_eq!(calls.lock().unwrap().calls.len(), 1);
    assert!(store.list_gateway_poison(&manager(), &integration()).await?.is_empty());

    drop(handle);
    record(&store, "Ev02", Duration::from_secs(60)).await?;
    let stopped = store
        .replay_gateway_poison(&Operator(manager()), &integration(), "Ev02", None)
        .await;
    assert!(
        stopped.as_ref().is_err_and(|error| error
            .downcast_ref::<crate::gateway_ingress::GatewayIntegrationNotConsumedError>()
            .is_some()),
        "{stopped:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_replay_goes_through_a_runtime_still_running_after_another_stops() -> Result<()> {
    let (_broker, _js, store) = poison_store().await?;
    record(&store, "Ev01", Duration::from_secs(60)).await?;
    let first = TestExecutor::default();
    let first_calls = first.state.clone();
    let first_handle = ingress(&store, first).start().await?;
    let second_handle = ingress(&store, TestExecutor::default()).start().await?;

    drop(second_handle);
    let outcome = store
        .replay_gateway_poison(&Operator(manager()), &integration(), "Ev01", None)
        .await?;

    assert_eq!(outcome, GatewayPoisonReplayOutcome::Succeeded);
    assert_eq!(first_calls.lock().unwrap().calls.len(), 1);
    drop(first_handle);
    Ok(())
}
