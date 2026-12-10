use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, PullConsumer, pull};
use async_nats::jetstream::{AckKind, Message};
use board_domain::gateway_ingress::{
    GatewayIngressError, GatewayIntegration, GatewayPoisonDelivery, gateway_payload_sha256,
};
use futures_util::StreamExt;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::{
    GatewayCommandError, GatewayCommandExecutor, GatewayDelivery, GatewayDeliveryId, GatewayFailure,
    GatewayFailureKind, GatewayIdentityResolver, GatewayIngressConfig, GatewayPoisonReplayOutcome,
    GatewayStreamBinding, GatewayTranslator, gateway_command_id, gateway_replay_command_id,
};
use crate::Store;
use crate::access::{AccessError, Caller};

/// A configured source runtime. Call [`Self::start`] to open the durable
/// consumers and begin dispatching.
pub struct GatewayIngress<T, X, I> {
    store: Store,
    config: GatewayIngressConfig,
    translator: Arc<T>,
    executor: Arc<X>,
    identity: Arc<I>,
}

impl<T, X, I> GatewayIngress<T, X, I>
where
    T: GatewayTranslator + 'static,
    X: GatewayCommandExecutor<T::Command> + 'static,
    I: GatewayIdentityResolver + 'static,
{
    pub fn new(store: Store, config: GatewayIngressConfig, translator: T, executor: X, identity: I) -> Self {
        Self {
            store,
            config,
            translator: Arc::new(translator),
            executor: Arc::new(executor),
            identity: Arc::new(identity),
        }
    }

    /// Replays poison records through this runtime's translator and executor.
    /// The replayer stays usable after [`Self::start`].
    pub fn replayer(&self) -> GatewayPoisonReplayer<T, X, I> {
        GatewayPoisonReplayer {
            store: self.store.clone(),
            config: self.config.clone(),
            translator: self.translator.clone(),
            executor: self.executor.clone(),
            identity: self.identity.clone(),
        }
    }

    /// Validates the configuration, binds every durable consumer, and starts
    /// one supervised task per gateway stream, plus one task per stream that
    /// prunes poison records past their retention.
    pub async fn start(self) -> Result<GatewayIngressHandle> {
        self.config.validate()?;
        for binding in &self.config.bindings {
            drop(open_consumer(&self.store, binding).await?);
        }
        let (shutdown, receiver) = watch::channel(false);
        let mut tasks = Vec::new();
        for binding in self.config.bindings.clone() {
            let store = self.store.clone();
            let translator = self.translator.clone();
            let executor = self.executor.clone();
            let identity = self.identity.clone();
            let shutdown = receiver.clone();
            let sweep_store = store.clone();
            let sweep_integration = binding.integration.clone();
            let sweep_shutdown = receiver.clone();
            tasks.push(tokio::spawn(async move {
                run_binding(store, binding, translator, executor, identity, shutdown).await;
            }));
            tasks.push(tokio::spawn(async move {
                sweep_poison(sweep_store, sweep_integration, sweep_shutdown).await;
            }));
        }
        Ok(GatewayIngressHandle { shutdown, tasks })
    }
}

/// Replays poison records of the integrations one runtime consumes.
pub struct GatewayPoisonReplayer<T, X, I> {
    store: Store,
    config: GatewayIngressConfig,
    translator: Arc<T>,
    executor: Arc<X>,
    identity: Arc<I>,
}

impl<T, X, I> Clone for GatewayPoisonReplayer<T, X, I> {
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            config: self.config.clone(),
            translator: self.translator.clone(),
            executor: self.executor.clone(),
            identity: self.identity.clone(),
        }
    }
}

impl<T, X, I> GatewayPoisonReplayer<T, X, I>
where
    T: GatewayTranslator + 'static,
    X: GatewayCommandExecutor<T::Command> + 'static,
    I: GatewayIdentityResolver + 'static,
{
    /// Runs an open poison record's delivery through the translator and
    /// executor again, under command ids derived from the record and its
    /// next replay attempt. A success resolves the record; a failure keeps it
    /// open with the new failure as its reason. The caller needs the tenant
    /// management role and Board management on every Board the delivery
    /// writes to; a denied replay records nothing.
    pub async fn replay(
        &self,
        caller: &Caller,
        integration: &GatewayIntegration,
        delivery_id: &str,
    ) -> Result<GatewayPoisonReplayOutcome> {
        self.store.authorize_gateway_poison_manager(caller)?;
        let binding = self
            .config
            .bindings
            .iter()
            .find(|binding| &binding.integration == integration)
            .context("gateway integration is not consumed by this runtime")?;
        let (record, kept) = self.store.gateway_poison_for_replay(integration, delivery_id).await?;
        let delivery = self.kept_delivery(binding, &record, kept).await?;
        let attempt = record.replay_attempts + 1;
        let processed = translate_and_execute(
            &self.store,
            binding,
            &self.translator,
            &self.executor,
            &self.identity,
            &delivery,
            Some(caller),
            |index| gateway_replay_command_id(integration, &delivery.delivery_id, attempt, index),
        )
        .await;
        let outcome = match processed {
            Ok(()) => GatewayPoisonReplayOutcome::Succeeded,
            Err(DeliveryError::Denied(error)) => return Err(error),
            Err(error) => GatewayPoisonReplayOutcome::Failed {
                reason: poison_reason(&format!("replay {attempt}: {}", error.reason())),
            },
        };
        self.store
            .settle_gateway_poison_replay(caller, integration, delivery_id, attempt, outcome.clone())
            .await?;
        Ok(outcome)
    }

    async fn kept_delivery(
        &self,
        binding: &GatewayStreamBinding,
        record: &trogonai_proto::board::gateway_ingress::state_v1::GatewayPoisonRecord,
        kept: trogonai_proto::board::gateway_ingress::v1::GatewayPoisonRecorded,
    ) -> Result<GatewayDelivery> {
        let mut headers = async_nats::HeaderMap::new();
        for header in &kept.headers {
            headers.append(header.name.as_str(), header.value.as_str());
        }
        let payload = if kept.payload_retained {
            kept.payload
        } else {
            let message = self
                .store
                .js
                .get_stream(&binding.stream_name)
                .await
                .with_context(|| format!("gateway stream '{}' is unavailable", binding.stream_name))?
                .get_raw_message(kept.stream_sequence)
                .await
                .map_err(|_| GatewayIngressError::NotReplayable)?;
            if kept.headers.is_empty() {
                headers = message.headers;
            }
            message.payload.to_vec()
        };
        anyhow::ensure!(
            gateway_payload_sha256(&payload) == record.payload_sha256,
            GatewayIngressError::NotReplayable
        );
        Ok(GatewayDelivery {
            integration: binding.integration.clone(),
            delivery_id: GatewayDeliveryId::new(record.delivery_id.clone())?,
            subject: record.subject.clone(),
            headers,
            payload,
            stream_sequence: kept.stream_sequence,
            delivery_count: 1,
        })
    }
}

/// Running gateway ingress consumers. Dropping the handle stops them.
pub struct GatewayIngressHandle {
    shutdown: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl GatewayIngressHandle {
    /// Waits for every consumer task to end. Tasks normally end only after
    /// [`Self::shutdown`] or when the handle is dropped.
    pub async fn wait(&mut self) -> Result<()> {
        for task in &mut self.tasks {
            task.await.context("gateway ingress task failed")?;
        }
        Ok(())
    }

    /// Stops all consumers and waits for their current delivery to settle.
    pub async fn shutdown(mut self) -> Result<()> {
        let _ = self.shutdown.send(true);
        self.wait().await
    }
}

impl Drop for GatewayIngressHandle {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn sweep_poison(store: Store, integration: GatewayIntegration, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(super::constants::POISON_SWEEP_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => {
                if let Err(error) = store.expire_gateway_poison(&integration).await {
                    tracing::warn!(%error, %integration, "gateway poison retention sweep failed");
                }
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return;
                }
            }
        }
    }
}

async fn open_consumer(store: &Store, binding: &GatewayStreamBinding) -> Result<PullConsumer> {
    let stream = store
        .js
        .get_stream(&binding.stream_name)
        .await
        .with_context(|| format!("gateway stream '{}' is unavailable", binding.stream_name))?;
    let config = pull::Config {
        durable_name: Some(binding.consumer_name.clone()),
        filter_subject: binding.subject_filter(),
        deliver_policy: DeliverPolicy::New,
        ack_policy: AckPolicy::Explicit,
        ack_wait: binding.ack_wait,
        max_deliver: binding.max_deliver,
        max_ack_pending: 1,
        ..Default::default()
    };
    let consumer = stream
        .get_or_create_consumer(&binding.consumer_name, config)
        .await
        .with_context(|| format!("gateway consumer '{}' could not be opened", binding.consumer_name))?;
    let current = &consumer.cached_info().config;
    anyhow::ensure!(
        current.ack_policy == AckPolicy::Explicit && current.filter_subject == binding.subject_filter(),
        "gateway consumer '{}' has a different ack policy or subject filter",
        binding.consumer_name
    );
    anyhow::ensure!(
        current.max_ack_pending == 1,
        "gateway consumer '{}' must allow exactly one pending delivery to keep deliveries in order",
        binding.consumer_name
    );
    Ok(consumer)
}

async fn run_binding<T, X, I>(
    store: Store,
    binding: GatewayStreamBinding,
    translator: Arc<T>,
    executor: Arc<X>,
    identity: Arc<I>,
    mut shutdown: watch::Receiver<bool>,
) where
    T: GatewayTranslator + 'static,
    X: GatewayCommandExecutor<T::Command> + 'static,
    I: GatewayIdentityResolver + 'static,
{
    let mut delay = Duration::from_millis(250);
    while !*shutdown.borrow() {
        if let Err(error) = run_consumer(&store, &binding, &translator, &executor, &identity, &mut shutdown).await {
            tracing::warn!(
                %error,
                integration = %binding.integration,
                stream = %binding.stream_name,
                "gateway ingress consumer will reconnect"
            );
        }
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
        }
        delay = (delay * 2).min(Duration::from_secs(5));
    }
}

async fn run_consumer<T, X, I>(
    store: &Store,
    binding: &GatewayStreamBinding,
    translator: &Arc<T>,
    executor: &Arc<X>,
    identity: &Arc<I>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<()>
where
    T: GatewayTranslator,
    X: GatewayCommandExecutor<T::Command>,
    I: GatewayIdentityResolver,
{
    let consumer = open_consumer(store, binding).await?;
    let current = &consumer.cached_info().config;
    let mut effective = binding.clone();
    effective.ack_wait = current.ack_wait;
    effective.max_deliver = current.max_deliver;
    let mut messages = consumer.messages().await?;
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return Ok(());
                }
            }
            next = messages.next() => {
                match next {
                    Some(Ok(message)) => {
                        settle_message(store, &effective, translator, executor, identity, message).await?;
                    }
                    Some(Err(error)) => return Err(error.into()),
                    None => return Ok(()),
                }
            }
        }
    }
}

async fn settle_message<T, X, I>(
    store: &Store,
    binding: &GatewayStreamBinding,
    translator: &Arc<T>,
    executor: &Arc<X>,
    identity: &Arc<I>,
    message: Message,
) -> Result<()>
where
    T: GatewayTranslator,
    X: GatewayCommandExecutor<T::Command>,
    I: GatewayIdentityResolver,
{
    let info = message.info().ok();
    let delivery_count = info.as_ref().map_or(1, |info| info.delivered);
    let stream_sequence = info.as_ref().map_or(0, |info| info.stream_sequence);
    let headers = message.headers.clone().unwrap_or_default();
    let delivery_id = match delivery_id(binding, &headers) {
        Some(delivery_id) => delivery_id,
        None => {
            let delivery_id = GatewayDeliveryId::new(format!("missing-{stream_sequence}"))?;
            let delivery = GatewayDelivery {
                integration: binding.integration.clone(),
                delivery_id: delivery_id.clone(),
                subject: message.subject.to_string(),
                headers,
                payload: message.payload.to_vec(),
                stream_sequence,
                delivery_count,
            };
            record_poison(store, binding, &delivery, "missing gateway delivery id").await?;
            message.ack().await.map_err(|error| anyhow!(error.to_string()))?;
            return Ok(());
        }
    };
    let delivery = GatewayDelivery {
        integration: binding.integration.clone(),
        delivery_id,
        subject: message.subject.to_string(),
        headers,
        payload: message.payload.to_vec(),
        stream_sequence,
        delivery_count,
    };
    let processed = with_progress(
        &message,
        binding.ack_wait,
        translate_and_execute(
            store,
            binding,
            translator,
            executor,
            identity,
            &delivery,
            None,
            |index| gateway_command_id(&delivery.integration, &delivery.delivery_id, index),
        ),
    )
    .await;
    let processed = processed.map(|processed| match processed {
        Ok(()) => Ok(()),
        Err(DeliveryError::Failure(failure)) if failure.kind() == GatewayFailureKind::Retry => Err(failure),
        Err(error) => Err(GatewayFailure::poison(anyhow!(error.reason()))),
    });
    match processed {
        Ok(Ok(())) => {
            message.ack().await.map_err(|error| anyhow!(error.to_string()))?;
        }
        Ok(Err(failure)) if failure.kind() == GatewayFailureKind::Poison => {
            record_poison(store, binding, &delivery, &failure.error().to_string()).await?;
            message.ack().await.map_err(|error| anyhow!(error.to_string()))?;
        }
        Ok(Err(failure))
            if failure.kind() == GatewayFailureKind::Retry
                && binding.max_deliver > 0
                && delivery_count >= binding.max_deliver =>
        {
            record_poison(
                store,
                binding,
                &delivery,
                &format!("retry exhausted: {}", failure.error()),
            )
            .await?;
            message.ack().await.map_err(|error| anyhow!(error.to_string()))?;
        }
        Ok(Err(failure)) => {
            tracing::warn!(
                %failure,
                integration = %binding.integration,
                delivery_id = %delivery.delivery_id,
                delivery_count,
                "gateway delivery will be retried"
            );
            message
                .ack_with(AckKind::Nak(Some(binding.nak_delay)))
                .await
                .map_err(|error| anyhow!(error.to_string()))?;
        }
        Err(error) => {
            tracing::warn!(%error, "gateway delivery progress heartbeat failed");
            message
                .ack_with(AckKind::Nak(Some(binding.nak_delay)))
                .await
                .map_err(|error| anyhow!(error.to_string()))?;
        }
    }
    Ok(())
}

fn delivery_id(binding: &GatewayStreamBinding, headers: &async_nats::HeaderMap) -> Option<GatewayDeliveryId> {
    let value = headers
        .get(async_nats::header::NATS_MESSAGE_ID)
        .map(|value| value.as_str())
        .or_else(|| {
            binding
                .delivery_id_header
                .as_deref()
                .and_then(|name| headers.get(name).map(|value| value.as_str()))
        })?;
    GatewayDeliveryId::new(value).ok()
}

async fn with_progress<F, T>(message: &Message, ack_wait: Duration, future: F) -> Result<T>
where
    F: std::future::Future<Output = T>,
{
    tokio::pin!(future);
    let mut heartbeat = tokio::time::interval((ack_wait / 3).max(Duration::from_millis(250)));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    heartbeat.tick().await;
    loop {
        tokio::select! {
            output = &mut future => return Ok(output),
            _ = heartbeat.tick() => {
                message
                    .ack_with(AckKind::Progress)
                    .await
                    .map_err(|error| anyhow!(error.to_string()))?;
            }
        }
    }
}

/// Why one delivery did not apply.
enum DeliveryError {
    /// Translation or a binding, identity, or retryable command failure.
    Failure(GatewayFailure),
    /// A translated command the executor will never accept.
    CommandPoison { index: usize, error: anyhow::Error },
    /// The replaying operator may not manage a Board the delivery writes to.
    Denied(anyhow::Error),
}

impl DeliveryError {
    fn reason(&self) -> String {
        match self {
            Self::Failure(failure) if failure.kind() == GatewayFailureKind::Poison => {
                format!("translation: {}", failure.error())
            }
            Self::Failure(failure) => failure.error().to_string(),
            Self::CommandPoison { index, error } => format!("command {index}: {error}"),
            Self::Denied(error) => error.to_string(),
        }
    }
}

impl From<GatewayFailure> for DeliveryError {
    fn from(failure: GatewayFailure) -> Self {
        Self::Failure(failure)
    }
}

/// Translates one delivery and executes its commands. With an `operator`,
/// every target Board is authorized for that operator before any command
/// runs.
#[allow(clippy::too_many_arguments)]
async fn translate_and_execute<T, X, I>(
    store: &Store,
    binding: &GatewayStreamBinding,
    translator: &Arc<T>,
    executor: &Arc<X>,
    identity: &Arc<I>,
    delivery: &GatewayDelivery,
    operator: Option<&Caller>,
    command_id: impl Fn(usize) -> trogon_decider_runtime::CommandId,
) -> Result<(), DeliveryError>
where
    T: GatewayTranslator,
    X: GatewayCommandExecutor<T::Command>,
    I: GatewayIdentityResolver,
{
    let translated = translator.translate(delivery).await?;
    let mut planned = Vec::new();
    for (index, translated) in translated.into_iter().enumerate() {
        let Some(location_binding) = store
            .gateway_binding(&delivery.integration, &translated.location)
            .await
            .map_err(GatewayFailure::retry)?
        else {
            tracing::info!(
                integration = %delivery.integration,
                location = translated.location.kind(),
                delivery_id = %delivery.delivery_id,
                "gateway delivery has no Board binding"
            );
            continue;
        };
        planned.push((index, location_binding.board_id().to_owned(), translated));
    }
    if let Some(operator) = operator {
        let boards = planned
            .iter()
            .map(|(_, board, _)| board.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        for board in boards {
            match store.authorize_gateway_board_manager(board, operator).await {
                Ok(()) => {}
                Err(error) if error.downcast_ref::<AccessError>().is_some() => {
                    return Err(DeliveryError::Denied(error));
                }
                Err(error) => return Err(GatewayFailure::retry(error).into()),
            }
        }
    }
    let mut callers = BTreeMap::<String, Option<Caller>>::new();
    for (index, board, translated) in planned {
        if !callers.contains_key(&board) {
            let caller = identity.resolve(binding, &board).await?;
            callers.insert(board.clone(), caller);
        }
        let Some(caller) = callers.get(&board).and_then(Clone::clone) else {
            return Err(GatewayFailure::retry(anyhow!("connector workload is not a current tenant member")).into());
        };
        let context = super::GatewayCommandContext {
            store,
            caller: &caller,
            integration: &delivery.integration,
            delivery_id: &delivery.delivery_id,
            board: &board,
            location: &translated.location,
            command_index: index,
            command_id: command_id(index),
        };
        match executor.execute(translated.command, context).await {
            Ok(()) | Err(GatewayCommandError::AlreadyApplied) => {}
            Err(GatewayCommandError::Retry(error)) => return Err(GatewayFailure::retry(error).into()),
            Err(GatewayCommandError::Poison(error)) => return Err(DeliveryError::CommandPoison { index, error }),
        }
    }
    Ok(())
}

fn poison_reason(reason: &str) -> String {
    reason.chars().take(1024).collect()
}

async fn record_poison(
    store: &Store,
    binding: &GatewayStreamBinding,
    delivery: &GatewayDelivery,
    reason: &str,
) -> Result<()> {
    let headers = delivery
        .headers
        .iter()
        .flat_map(|(name, values)| {
            values
                .iter()
                .map(move |value| (name.to_string(), value.as_str().to_owned()))
        })
        .collect();
    let kept = GatewayPoisonDelivery {
        delivery_id: delivery.delivery_id.as_str().to_owned(),
        subject: delivery.subject.clone(),
        stream_sequence: delivery.stream_sequence,
        headers,
        payload: delivery.payload.clone(),
    };
    store
        .record_gateway_poison(
            &binding.integration,
            kept,
            &poison_reason(reason),
            binding.poison_retention,
        )
        .await
}
