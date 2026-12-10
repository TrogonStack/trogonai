use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, PullConsumer, pull};
use async_nats::jetstream::{AckKind, Message};
use board_domain::gateway_ingress::GatewayIntegration;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::{
    GatewayCommandError, GatewayCommandExecutor, GatewayDelivery, GatewayDeliveryId, GatewayFailure,
    GatewayFailureKind, GatewayIdentityResolver, GatewayIngressConfig, GatewayStreamBinding, GatewayTranslator,
    gateway_command_id,
};
use crate::Store;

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

    /// Validates the configuration, binds every durable consumer, and starts
    /// one supervised task per gateway stream.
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
            tasks.push(tokio::spawn(async move {
                run_binding(store, binding, translator, executor, identity, shutdown).await;
            }));
        }
        Ok(GatewayIngressHandle { shutdown, tasks })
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
            record_poison(store, &binding.integration, &delivery, "missing gateway delivery id").await?;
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
        translate_and_execute(store, binding, translator, executor, identity, &delivery),
    )
    .await;
    match processed {
        Ok(Ok(())) => {
            message.ack().await.map_err(|error| anyhow!(error.to_string()))?;
        }
        Ok(Err(failure)) if failure.kind() == GatewayFailureKind::Poison => {
            record_poison(
                store,
                &binding.integration,
                &delivery,
                &format!("translation: {}", failure.error()),
            )
            .await?;
            message.ack().await.map_err(|error| anyhow!(error.to_string()))?;
        }
        Ok(Err(failure))
            if failure.kind() == GatewayFailureKind::Retry
                && binding.max_deliver > 0
                && delivery_count >= binding.max_deliver =>
        {
            record_poison(
                store,
                &binding.integration,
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

async fn translate_and_execute<T, X, I>(
    store: &Store,
    binding: &GatewayStreamBinding,
    translator: &Arc<T>,
    executor: &Arc<X>,
    identity: &Arc<I>,
    delivery: &GatewayDelivery,
) -> Result<(), GatewayFailure>
where
    T: GatewayTranslator,
    X: GatewayCommandExecutor<T::Command>,
    I: GatewayIdentityResolver,
{
    let translated = translator.translate(delivery).await?;
    let mut callers = BTreeMap::<String, Option<crate::access::Caller>>::new();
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
        let board = location_binding.board_id().to_owned();
        if !callers.contains_key(&board) {
            let caller = identity.resolve(binding, &board).await?;
            callers.insert(board.clone(), caller);
        }
        let Some(caller) = callers.get(&board).and_then(Clone::clone) else {
            return Err(GatewayFailure::retry(anyhow!(
                "connector workload is not a current tenant member"
            )));
        };
        let context = super::GatewayCommandContext {
            store,
            caller: &caller,
            integration: &delivery.integration,
            delivery_id: &delivery.delivery_id,
            board: &board,
            location: &translated.location,
            command_index: index,
            command_id: gateway_command_id(&delivery.integration, &delivery.delivery_id, index),
        };
        match executor.execute(translated.command, context).await {
            Ok(()) | Err(GatewayCommandError::AlreadyApplied) => {}
            Err(GatewayCommandError::Retry(error)) => return Err(GatewayFailure::retry(error)),
            Err(GatewayCommandError::Poison(error)) => {
                record_poison(
                    store,
                    &delivery.integration,
                    delivery,
                    &format!("command {index}: {error}"),
                )
                .await
                .map_err(GatewayFailure::retry)?;
                return Ok(());
            }
        }
    }
    Ok(())
}

async fn record_poison(
    store: &Store,
    integration: &GatewayIntegration,
    delivery: &GatewayDelivery,
    reason: &str,
) -> Result<()> {
    let payload_sha256 = hex::encode(Sha256::digest(&delivery.payload));
    let reason = reason.chars().take(1024).collect::<String>();
    store
        .record_gateway_poison(
            integration,
            delivery.delivery_id.as_str(),
            &delivery.subject,
            &reason,
            &payload_sha256,
        )
        .await
}
