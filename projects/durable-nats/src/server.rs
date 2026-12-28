use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::kv::Operation;
use futures::StreamExt;
use url::Url;

use crate::debug::DebugMode;
use crate::pipeline::{flush_outbox, NatsIo, OutboxStatus, RequestExecutor};
use crate::protocol::{OutgoingMessage, OutgoingTimeout, RawRequest};
use crate::recovery::{origins_with_sendable_outbox, OutboxRecovery};
use crate::stream::{ensure_kv, DEBUG_KEY, STREAM_NAME};

/// Subscribes to the specified partitions and processes messages until the watch channel closes.
#[allow(clippy::too_many_arguments)]
pub async fn serve(
    ctx: tokio::sync::watch::Receiver<bool>,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    server_url: String,
    retry_ttl: i64,
    partitions: usize,
    subscribe_to: Vec<usize>,
    debug: bool,
) -> anyhow::Result<()> {
    serve_with_debug_flag(
        ctx,
        nc,
        js,
        server_url,
        retry_ttl,
        partitions,
        subscribe_to,
        debug,
        DebugMode::default(),
        None,
    )
    .await
}

/// Fired once a transport is accepting requests.
pub type Ready = tokio::sync::oneshot::Sender<()>;

pub fn validate_broker_version(nc: &async_nats::Client) -> anyhow::Result<()> {
    let version = semver::Version::parse(&nc.server_info().version)?;
    anyhow::ensure!(
        version >= semver::Version::new(2, 14, 0),
        "NATS 2.14 or newer is required for cron scheduling"
    );
    Ok(())
}

/// Like [`serve`], but shares the caller's debug-mode flag so other
/// transports (the Connect-RPC door) observe the same debug state.
#[allow(clippy::too_many_arguments)]
pub async fn serve_with_debug_flag(
    ctx: tokio::sync::watch::Receiver<bool>,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    server_url: String,
    retry_ttl: i64,
    partitions: usize,
    subscribe_to: Vec<usize>,
    debug: bool,
    debug_mode: DebugMode,
    ready: Option<Ready>,
) -> anyhow::Result<()> {
    serve_with_debug_flag_and_max_deliver(
        ctx,
        nc,
        js,
        server_url,
        retry_ttl,
        partitions,
        subscribe_to,
        debug,
        debug_mode,
        ready,
        None,
    )
    .await
}

/// Like [`serve_with_debug_flag`], with an optional request delivery cap.
#[allow(clippy::too_many_arguments)]
pub async fn serve_with_debug_flag_and_max_deliver(
    ctx: tokio::sync::watch::Receiver<bool>,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    server_url: String,
    retry_ttl: i64,
    partitions: usize,
    subscribe_to: Vec<usize>,
    debug: bool,
    debug_mode: DebugMode,
    ready: Option<Ready>,
    max_deliver: Option<i64>,
) -> anyhow::Result<()> {
    serve_with_debug_flag_max_deliver_and_limit(
        ctx,
        nc,
        js,
        server_url,
        retry_ttl,
        partitions,
        subscribe_to,
        debug,
        debug_mode,
        ready,
        max_deliver,
        None,
    )
    .await
}

/// Like [`serve_with_debug_flag_and_max_deliver`], with an optional upper
/// bound on how long one task acquisition may keep ownership.
#[allow(clippy::too_many_arguments)]
pub async fn serve_with_debug_flag_max_deliver_and_limit(
    ctx: tokio::sync::watch::Receiver<bool>,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    server_url: String,
    retry_ttl: i64,
    partitions: usize,
    subscribe_to: Vec<usize>,
    debug: bool,
    debug_mode: DebugMode,
    ready: Option<Ready>,
    max_deliver: Option<i64>,
    task_execution_limit: Option<i64>,
) -> anyhow::Result<()> {
    validate_broker_version(&nc)?;
    let settings = ServerSettings {
        retry_ttl,
        partitions,
        subscribe_to,
        debug,
        max_deliver,
        task_execution_limit,
        partition_concurrency: 1,
    };
    settings.validate()?;
    let kv = ensure_kv(&js).await?;
    serve_configured(ctx, nc, js, kv, settings, server_url, debug_mode, ready).await
}

pub struct ServerSettings {
    pub retry_ttl: i64,
    pub partitions: usize,
    pub subscribe_to: Vec<usize>,
    pub debug: bool,
    pub max_deliver: Option<i64>,
    pub task_execution_limit: Option<i64>,
    pub partition_concurrency: u8,
}

impl ServerSettings {
    fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.partitions > 0,
            "at least one workflow partition is required"
        );
        anyhow::ensure!(
            self.subscribe_to
                .iter()
                .all(|partition| *partition < self.partitions),
            "subscribed partitions must be below the configured partition count"
        );
        anyhow::ensure!(
            (1..=64).contains(&self.partition_concurrency),
            "partition concurrency must be between 1 and 64"
        );
        Ok(())
    }
}

/// Serve the NATS transport against storage verified during bootstrap.
#[allow(clippy::too_many_arguments)]
pub async fn serve_configured(
    mut ctx: tokio::sync::watch::Receiver<bool>,
    nc: async_nats::Client,
    js: async_nats::jetstream::Context,
    kv: async_nats::jetstream::kv::Store,
    settings: ServerSettings,
    server_url: String,
    debug_mode: DebugMode,
    ready: Option<Ready>,
) -> anyhow::Result<()> {
    validate_broker_version(&nc)?;
    settings.validate()?;
    let ServerSettings {
        retry_ttl,
        partitions,
        mut subscribe_to,
        debug,
        max_deliver,
        task_execution_limit,
        partition_concurrency,
    } = settings;
    if subscribe_to.is_empty() {
        subscribe_to.extend(0..partitions);
    } else {
        subscribe_to.sort_unstable();
        subscribe_to.dedup();
    }

    crate::blob_gc::start(
        nc.clone(),
        kv.clone(),
        crate::clock::ServerClock::process(),
        ctx.clone(),
    );
    crate::clock_sync::start(
        kv.clone(),
        crate::clock::ServerClock::process(),
        ctx.clone(),
    )
    .await;
    crate::recovery::start(
        nc.clone(),
        js.clone(),
        kv.clone(),
        debug_mode.clone(),
        ctx.clone(),
    );
    // Subscribe before creating consumers so a retained request that reaches
    // its delivery cap during startup cannot emit an advisory before the
    // operator signal is listening.
    let advisories = if max_deliver.is_some() {
        Some(
            nc.subscribe("$JS.EVENT.ADVISORY.CONSUMER.MAX_DELIVERIES.>")
                .await?,
        )
    } else {
        None
    };
    let consumers = crate::stream::subscribe_with_limits(
        &js,
        &subscribe_to,
        max_deliver,
        partition_concurrency,
    )
    .await?;

    if let Some(advisories) = advisories {
        let advisory_ctx = ctx.clone();
        tokio::spawn(async move {
            if let Err(error) = observe_max_delivery_advisories(advisories, advisory_ctx).await {
                tracing::warn!(%error, "max-delivery advisory observer stopped");
            }
        });
    }

    if debug {
        let kv_watch = kv.clone();
        let nc_watch = nc.clone();
        let js_watch = js.clone();
        let debug_mode_watch = debug_mode.clone();
        let mut ctx_watch = ctx.clone();
        tokio::spawn(async move {
            // Re-establish the watch on stream errors; exiting would freeze
            // debug_mode at its last value for the life of the server.
            'reconnect: loop {
                if !*ctx_watch.borrow() {
                    return;
                }
                // Replay the latest put or tombstone. A stop that committed
                // during disconnection must release the deferred outboxes.
                let mut watcher = match kv_watch.watch_with_history(DEBUG_KEY).await {
                    Ok(w) => w,
                    Err(e) => {
                        tracing::error!(err = %e, "kv watch; retrying");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue 'reconnect;
                    }
                };
                loop {
                    tokio::select! {
                        _ = ctx_watch.changed() => {
                            if !*ctx_watch.borrow() {
                                return;
                            }
                        }
                        entry_opt = watcher.next() => {
                            let entry = match entry_opt {
                                Some(Ok(e)) => e,
                                Some(Err(e)) => {
                                    tracing::warn!(err = %e, "kv watch stream error; reconnecting");
                                    tokio::time::sleep(Duration::from_secs(1)).await;
                                    continue 'reconnect;
                                }
                                None => {
                                    tracing::warn!("kv watch stream closed; reconnecting");
                                    tokio::time::sleep(Duration::from_secs(1)).await;
                                    continue 'reconnect;
                                }
                            };
                            let active = entry.operation != Operation::Delete
                                && entry.operation != Operation::Purge;
                            debug_mode_watch.set(active);
                            if !active {
                                flush_all_outboxes(&nc_watch, &js_watch, &kv_watch).await;
                            }
                        }
                    }
                }
            }
        });
    }

    let mut handles = Vec::new();
    for consumer in consumers {
        let nc_c = nc.clone();
        let js_c = js.clone();
        let kv_c = kv.clone();
        let dm = debug_mode.clone();
        let su = server_url.clone();
        let rt = retry_ttl;
        let ctx_c = ctx.clone();
        let handle = tokio::spawn(async move {
            let executor = RequestExecutor::default();
            let mut origins = OriginQueue::default();
            let transport = (&nc_c, &js_c, &kv_c, &executor, &dm, su.as_str());
            deliveries(&consumer, &ctx_c)
                .for_each_concurrent(usize::from(partition_concurrency), |msg| {
                    let request = serde_json::from_slice::<RawRequest>(&msg.payload);
                    let turn = request
                        .as_ref()
                        .ok()
                        .filter(|_| partition_concurrency > 1)
                        .map(|req| origins.enqueue(&req.head.origin));
                    async move {
                        let _turn = match turn {
                            Some(turn) => Some(turn.lock_owned().await),
                            None => None,
                        };
                        let header = |name| {
                            let mut values = msg.headers.as_ref()?.get_all(name);
                            let value = values.next()?;
                            values.next().is_none().then_some(value.as_str())
                        };
                        let (nc, js, kv, executor, dm, url) = transport;
                        durable_nats_tracing::server(
                            "nats",
                            header("traceparent"),
                            header("tracestate"),
                            process_message_with_limit(
                                nc,
                                js,
                                kv,
                                executor,
                                debug,
                                dm,
                                &msg,
                                request,
                                url,
                                rt,
                                task_execution_limit,
                            ),
                        )
                        .await;
                    }
                })
                .await;
        });
        handles.push(handle);
    }

    if let Some(ready) = ready {
        let _ = ready.send(());
    }

    // Wait for shutdown signal.
    loop {
        if ctx.changed().await.is_err() {
            break;
        }
        if !*ctx.borrow() {
            break;
        }
    }

    // Cooperative drain: workers observe the watch flag at the top of their
    // loop, so joining lets in-flight messages finish (ack or nak) instead of
    // dropping them mid-CAS. Fall back to abort only if a worker hangs.
    let drain = futures::future::join_all(handles.iter_mut());
    if tokio::time::timeout(Duration::from_secs(10), drain)
        .await
        .is_err()
    {
        for h in &handles {
            h.abort();
        }
    }
    Ok(())
}

/// Only queued and running deliveries keep an origin alive. Independent
/// engines still arbitrate conflicting commits through the origin revision.
#[derive(Default)]
struct OriginQueue {
    locks: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

impl OriginQueue {
    fn enqueue(&mut self, origin: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        self.locks.entry(origin.to_owned()).or_default().clone()
    }
}

fn deliveries<'a>(
    consumer: &'a async_nats::jetstream::consumer::PullConsumer,
    ctx: &'a tokio::sync::watch::Receiver<bool>,
) -> impl futures::Stream<Item = async_nats::jetstream::Message> + 'a {
    futures::stream::unfold((), move |()| async move {
        let mut backoff = Duration::from_millis(100);
        while *ctx.borrow() && ctx.has_changed().is_ok() {
            // One outstanding pull per partition allows new engines to join
            // without waiting for another engine's prefetch queue to drain.
            match consumer
                .batch()
                .max_messages(1)
                .expires(Duration::from_secs(1))
                .messages()
                .await
            {
                Ok(mut messages) => match messages.next().await {
                    Some(Ok(msg)) => return Some((msg, ())),
                    None => continue,
                    Some(Err(e)) => tracing::warn!(err = %e, "message stream error"),
                },
                Err(e) => tracing::warn!(err = %e, "consumer fetch"),
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(5));
        }
        None
    })
}

async fn observe_max_delivery_advisories(
    mut advisories: async_nats::Subscriber,
    mut ctx: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    loop {
        tokio::select! {
            message = advisories.next() => {
                let Some(message) = message else { break };
                match serde_json::from_slice::<serde_json::Value>(&message.payload) {
                    Ok(payload) => tracing::warn!(
                        stream = %payload["stream"].as_str().unwrap_or("unknown"),
                        consumer = %payload["consumer"].as_str().unwrap_or("unknown"),
                        stream_seq = %payload["stream_seq"].as_u64().unwrap_or_default(),
                        deliveries = %payload["deliveries"].as_u64().unwrap_or_default(),
                        "request delivery quarantined at max-deliveries"
                    ),
                    Err(error) => tracing::warn!(%error, "malformed max-delivery advisory"),
                }
            }
            changed = ctx.changed() => {
                if changed.is_err() || !*ctx.borrow() { break; }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn process_message_with_limit(
    nc: &async_nats::Client,
    js: &async_nats::jetstream::Context,
    kv: &async_nats::jetstream::kv::Store,
    executor: &RequestExecutor,
    debug: bool,
    debug_mode: &DebugMode,
    msg: &async_nats::jetstream::Message,
    request: Result<RawRequest, serde_json::Error>,
    server_url: &str,
    retry_ttl: i64,
    task_execution_limit: Option<i64>,
) {
    tracing::debug!(payload_bytes = msg.payload.len(), "message received");

    let clock = crate::clock::ServerClock::process();
    let recovery = OutboxRecovery::process();
    if let Ok(info) = msg.info() {
        if info.delivered == 1 {
            clock.observe((info.published.unix_timestamp_nanos() / 1_000_000) as i64);
        }
    }

    let reply_to = msg
        .headers
        .as_ref()
        .and_then(|h| h.get("Workflow-Reply-To"))
        .map(|v| v.as_str().to_owned())
        .unwrap_or_default();

    if reply_to.is_empty() {
        if let Err(e) = msg.ack_with(async_nats::jetstream::AckKind::Term).await {
            durable_nats_tracing::error();
            tracing::warn!(err = %e, "msg term");
        }
        return;
    }

    let req = match request {
        Ok(r) => r,
        Err(_) => {
            publish_reply(
                nc,
                reply_to,
                crate::protocol::response("", "", 400, "bad request"),
            )
            .await;
            if let Err(e) = msg.ack_with(async_nats::jetstream::AckKind::Term).await {
                durable_nats_tracing::error();
                tracing::warn!(err = %e, "msg term");
            }
            return;
        }
    };

    let origin = req.head.origin.clone();
    if crate::validate::validate_nats_request_head(&origin, &req.head.corr_id, &req.head.version)
        .is_err()
    {
        publish_reply(
            nc,
            reply_to,
            crate::protocol::response(&req.kind, &req.head.corr_id, 400, "bad request"),
        )
        .await;
        if let Err(e) = msg.ack_with(async_nats::jetstream::AckKind::Term).await {
            durable_nats_tracing::error();
            tracing::warn!(err = %e, "msg term");
        }
        return;
    }

    let is_debug_request = req.kind.starts_with("debug.");
    let debug_mode_active = debug_mode.is_active();

    if req.kind == crate::engine::ENGINE_INFO_KIND {
        let resp = crate::engine::info_response(&req.head);
        publish_reply(nc, reply_to, resp).await;
        if let Err(e) = msg.ack().await {
            durable_nats_tracing::error();
            tracing::warn!(err = %e, "msg ack");
        }
        return;
    }

    // Handle debug requests outside the normal CAS loop.
    if is_debug_request {
        if !debug {
            let resp =
                crate::protocol::response(&req.kind, &req.head.corr_id, 501, "not implemented");
            publish_reply(nc, reply_to, resp).await;
            if let Err(e) = msg.ack().await {
                durable_nats_tracing::error();
                tracing::warn!(err = %e, "msg ack");
            }
            return;
        }
        let resp = handle_debug_request(js, kv, &req, debug_mode_active).await;
        if let Some(resp) = resp {
            publish_reply(nc, reply_to, resp).await;
        }
        if let Err(e) = msg.ack().await {
            durable_nats_tracing::error();
            tracing::warn!(err = %e, "msg ack");
        }
        return;
    }

    let resp = match executor
        .execute(
            NatsIo { nc, js, kv },
            &origin,
            &req,
            crate::pipeline::ExecuteOptions {
                now: 0,
                // Transport headers belong to this delivery only.
                headers: None,
                debug: debug && debug_mode_active,
                publish_outbox: !debug_mode_active,
                server_url,
                retry_ttl,
                clock: &clock,
                recovery: &recovery,
            },
            task_execution_limit,
            crate::events::Transport::Nats,
        )
        .await
    {
        Ok(resp) => resp,
        Err(e @ crate::pipeline::ExecuteError::StateTooLarge { .. }) => {
            tracing::warn!(err = %e, origin = %origin, "request rejected");
            publish_reply(
                nc,
                reply_to,
                crate::protocol::response(&req.kind, &req.head.corr_id, 400, e.to_string()),
            )
            .await;
            if let Err(e) = msg.ack_with(async_nats::jetstream::AckKind::Term).await {
                durable_nats_tracing::error();
                tracing::warn!(err = %e, "msg term");
            }
            return;
        }
        Err(e @ crate::pipeline::ExecuteError::ArchiveUnavailable) => {
            durable_nats_tracing::error();
            tracing::error!(err = %e, origin = %origin, "request needs an unreadable run archive");
            publish_reply(
                nc,
                reply_to,
                crate::archive::unavailable_response(&req.kind, &req.head.corr_id),
            )
            .await;
            if let Err(e) = msg.ack_with(async_nats::jetstream::AckKind::Term).await {
                tracing::warn!(err = %e, "msg term");
            }
            return;
        }
        Err(e) => {
            durable_nats_tracing::error();
            tracing::error!(err = %e, origin = %origin, "execute request");
            if let Err(e) = msg
                .ack_with(async_nats::jetstream::AckKind::Nak(Some(
                    crate::constants::REQUEST_REDELIVERY_DELAY,
                )))
                .await
            {
                tracing::warn!(err = %e, "msg nak");
            }
            return;
        }
    };

    // Respond and ack.
    if let Some(mut resp_bytes) = resp {
        if req.kind == "promise.get" {
            resp_bytes = fit_journal_reply(resp_bytes, nc.server_info().max_payload);
        }
        publish_reply(nc, reply_to, resp_bytes).await;
    }
    if let Err(e) = msg.ack().await {
        durable_nats_tracing::error();
        tracing::warn!(err = %e, "msg ack");
    }
}

fn fit_journal_reply(response: Vec<u8>, limit: usize) -> Vec<u8> {
    if limit == 0 || response.len() <= limit {
        return response;
    }
    let Ok(mut envelope) = serde_json::from_slice::<serde_json::Value>(&response) else {
        return response;
    };
    if let Some(data) = envelope
        .get_mut("data")
        .and_then(serde_json::Value::as_object_mut)
    {
        if data.remove("journalTail").is_some() {
            data.remove("journalComplete");
            return serde_json::to_vec(&envelope).unwrap_or(response);
        }
    }
    response
}

async fn publish_reply(nc: &async_nats::Client, reply_to: String, response: Vec<u8>) {
    if let Err(e) =
        durable_nats_tracing::operation("publish reply", nc.publish(reply_to, response.into()))
            .await
    {
        durable_nats_tracing::error();
        tracing::error!(err = %e, "publish");
    }
}

async fn handle_debug_request(
    js: &async_nats::jetstream::Context,
    kv: &async_nats::jetstream::kv::Store,
    req: &RawRequest,
    _debug_mode: bool,
) -> Option<Vec<u8>> {
    match req.kind.as_str() {
        "debug.start" => Some(crate::debug::handle_debug_start(kv, &req.head).await),
        "debug.stop" => Some(crate::debug::handle_debug_stop(kv, &req.head).await),
        "debug.reset" => Some(crate::debug::handle_debug_reset(js, kv, &req.head).await),
        "debug.tick" => {
            let data: crate::protocol::DebugTickData = match serde_json::from_str(req.data.get()) {
                Ok(d) => d,
                Err(_) => {
                    return Some(crate::protocol::response(
                        &req.kind,
                        &req.head.corr_id,
                        400,
                        "bad request",
                    ))
                }
            };
            // Cross-field: time must match head debug_time if set.
            if let Some(dt) = req.head.debug_time {
                if data.time != dt {
                    return Some(crate::protocol::response(
                        &req.kind,
                        &req.head.corr_id,
                        400,
                        "bad request",
                    ));
                }
            }
            Some(crate::debug::handle_debug_tick(kv, &req.head, &data).await)
        }
        "debug.snap" => Some(crate::debug::handle_debug_snap(kv, &req.head).await),
        _ => Some(crate::protocol::response(
            &req.kind,
            &req.head.corr_id,
            400,
            "bad request",
        )),
    }
}

/// Sends every outbox debug mode deferred.
async fn flush_all_outboxes(
    nc: &async_nats::Client,
    js: &async_nats::jetstream::Context,
    kv: &async_nats::jetstream::kv::Store,
) {
    let clock = crate::clock::ServerClock::process();
    let io = NatsIo { nc, js, kv };
    for origin in origins_with_sendable_outbox(kv, &clock).await {
        let mut cache = HashMap::new();
        if flush_outbox(&io, &mut cache, &origin, &clock).await == OutboxStatus::Stalled {
            OutboxRecovery::process().schedule(&origin);
        }
    }
}

pub async fn publish_messages(
    nc: &async_nats::Client,
    js: &async_nats::jetstream::Context,
    msgs: &[OutgoingMessage],
) -> anyhow::Result<()> {
    for m in msgs {
        let subject = delivery_subject(&m.address)?;

        let mut headers = async_nats::HeaderMap::new();
        if let Some(hmap) = &m.headers {
            for (k, v) in hmap {
                headers.insert(k.as_str(), v.as_str());
            }
        }

        if m.confirm {
            // Outbox keys are local to an origin, while JetStream's dedup
            // window is shared by all destinations.
            if !m.key.is_empty() {
                let id = serde_json::to_string(&(&subject, &m.key))?;
                headers.insert("Nats-Msg-Id", id.as_str());
            }
            js.publish_with_headers(subject, headers, m.message.get().as_bytes().to_vec().into())
                .await?
                .await?;
        } else {
            nc.publish_with_headers(subject, headers, m.message.get().as_bytes().to_vec().into())
                .await?;
        }
    }
    Ok(())
}

fn delivery_subject(address: &str) -> anyhow::Result<String> {
    let subject = if let Some(subject) = address.strip_prefix("nats://") {
        let url =
            Url::parse(address).map_err(|_| anyhow::anyhow!("invalid NATS delivery address"))?;
        anyhow::ensure!(
            url.host_str().is_some_and(|host| !host.is_empty())
                && url.username().is_empty()
                && url.password().is_none()
                && url.port().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "NATS delivery address must identify a subject"
        );
        subject.to_owned()
    } else {
        anyhow::ensure!(
            !address.contains("://"),
            "unsupported delivery address scheme"
        );
        address.to_owned()
    };
    anyhow::ensure!(
        subject.split('.').all(|token| !token.is_empty())
            && !subject
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '*' | '>' | '\0')),
        "delivery address must identify a concrete NATS subject"
    );
    Ok(subject)
}

pub async fn publish_timeouts(
    js: &async_nats::jetstream::Context,
    timeouts: &[OutgoingTimeout],
) -> anyhow::Result<()> {
    let mut stream: Option<async_nats::jetstream::stream::Stream> = None;
    for t in timeouts {
        match t.op.as_str() {
            "publish" => {
                // No Nats-Msg-Id here: duplicate timeout firings are already
                // idempotent (state/version/timeout_at guards), while dedup
                // would wrongly swallow a re-created timeout that reuses the
                // same subject and schedule within the dedup window.
                let mut headers = async_nats::HeaderMap::new();
                let mut schedule = t.schedule_at.clone();
                if let Some(at) = schedule.strip_prefix("@at ") {
                    let deadline = chrono::DateTime::parse_from_rfc3339(at)?;
                    // The broker stores schedules as signed nanoseconds. A
                    // checkpoint wakes the existing not-before rearm path.
                    let checkpoint = crate::clock::ServerClock::process()
                        .now()
                        .saturating_add(crate::protocol::MAX_TTL_MS)
                        .min(i64::MAX / 1_000_000 - 1_000)
                        .div_euclid(1_000)
                        * 1_000;
                    if deadline.timestamp_millis() > checkpoint {
                        schedule = crate::protocol::schedule_at(checkpoint);
                    }
                }
                headers.insert("Nats-Schedule", schedule.as_str());
                headers.insert("Nats-Schedule-Target", t.target.as_str());
                if let Some(hmap) = &t.headers {
                    for (k, v) in hmap {
                        headers.insert(k.as_str(), v.as_str());
                    }
                }
                let body = t
                    .message
                    .as_ref()
                    .map(|m| m.get().as_bytes().to_vec())
                    .unwrap_or_default();
                js.publish_with_headers(t.subject.clone(), headers, body.into())
                    .await?
                    .await?;
            }
            "purge" => {
                if stream.is_none() {
                    stream = Some(js.get_stream(STREAM_NAME).await?);
                }
                if let Some(ref s) = stream {
                    s.purge().filter(t.subject.clone()).await?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod journal_reply_tests {
    use super::fit_journal_reply;

    #[test]
    fn journal_get_discards_completion_with_the_tail_if_the_broker_limit_is_smaller() {
        let full = crate::protocol::response(
            "promise.get",
            "c",
            200,
            serde_json::json!({
                "promise":{"id":"p/0"},
                "journalTail":[{"id":"p/1"}],
                "journalComplete":true,
            }),
        );
        assert_eq!(fit_journal_reply(full.clone(), full.len()), full);
        let limit = full.len() - 1;
        let single = fit_journal_reply(full, limit);
        assert!(single.len() <= limit);
        let envelope: serde_json::Value = serde_json::from_slice(&single).unwrap();
        assert_eq!(envelope["head"]["corrId"], "c");
        assert_eq!(
            envelope["data"],
            serde_json::json!({"promise":{"id":"p/0"}})
        );
    }
}

#[cfg(test)]
mod partition_tests {
    use super::OriginQueue;

    #[tokio::test]
    async fn only_the_same_origin_waits_for_a_running_turn() {
        let mut queue = OriginQueue::default();
        let first = queue.enqueue("a").lock_owned().await;
        let next = queue.enqueue("a");
        assert!(next.try_lock().is_err());
        let concurrent = queue.enqueue("b").try_lock_owned().unwrap();
        drop(first);
        assert!(next.try_lock().is_ok());
        drop((next, concurrent));
        let _active = queue.enqueue("c");
        assert_eq!(queue.locks.len(), 1);
    }
}
