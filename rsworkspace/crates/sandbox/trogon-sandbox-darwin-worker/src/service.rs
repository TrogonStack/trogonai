use std::{future::Future, sync::Arc, time::Duration};
use trogon_sandbox_contract::{
    DarwinSnapshotId, LeaseError, NativeSnapshotDeleteRequest, NativeSnapshotDeleteResponse,
};
use trogon_sandbox_protocol::terminal_receipt::TerminalQuery;

use anyhow::{Context, Result, ensure};
use async_nats::{Client, Message};
use futures::StreamExt;
use serde::Serialize;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderDispatchPayload, ProviderDispatchReply, ProviderKind};
use trogon_sandbox_protocol::{
    AuthorityConfig, AuthorityGuard, AuthorityHostError, AuthorityMode, DEFAULT_HEARTBEAT_INTERVAL,
    LedgerAuthorityHost, NatsAuthorityOracle, VerifiedRequest, decode_verified, spawn_heartbeat_loop, subjects,
    subscribe_verified, subscribe_verified_context,
};
use trogon_std::env::SystemEnv;

use crate::{assignments::Assignments, operations, terminals::Terminals};

async fn reply(client: &Client, message: &Message, body: &impl Serialize) -> Result<()> {
    if let Some(subject) = &message.reply {
        client
            .publish(subject.clone(), serde_json::to_vec(body)?.into())
            .await?;
    }
    Ok(())
}

async fn dispatch(client: Client, state: Arc<Assignments>, message: Message) -> Result<()> {
    let response = match decode_verified::<ProviderDispatchPayload>(&message.payload, Some(state.ledger.worker_id())) {
        Ok(payload) => match state.launch(payload).await {
            Ok(grant) => ProviderDispatchReply::Granted(grant),
            Err(error) => {
                tracing::warn!(%error, "Darwin guest allocation failed");
                ProviderDispatchReply::LaunchFailed {
                    provider_error: error.to_string(),
                }
            }
        },
        Err(error) => ProviderDispatchReply::DispatchRejected {
            decode_error: error.to_string(),
        },
    };
    reply(&client, &message, &response).await
}

async fn delete_snapshot(client: Client, state: Arc<Assignments>, verified: VerifiedRequest) -> Result<()> {
    let request: NativeSnapshotDeleteRequest = serde_json::from_slice(&verified.message.payload)?;
    let scope = verified.scope.context("unsigned snapshot deletion")?;
    ensure!(
        scope.scope().tenant == request.tenant,
        "snapshot tenant differs from the signed request"
    );
    if request.reference.provider != ProviderKind::DarwinVm
        || !DarwinSnapshotId::matches_worker(request.reference.id.as_str(), state.ledger.worker_id())
    {
        return Ok(());
    }
    let outcome = match state.delete_snapshot(&request).await {
        Ok(true) => NativeSnapshotDeleteResponse::Deleted,
        Ok(false) => NativeSnapshotDeleteResponse::NotFound,
        Err(error) => NativeSnapshotDeleteResponse::Denied(LeaseError::Backend {
            message: error.to_string(),
        }),
    };
    reply(&client, &verified.message, &outcome).await
}

async fn cleanup(client: Client, state: Arc<Assignments>, verified: VerifiedRequest) -> Result<()> {
    let request: ProviderCleanupRequest = serde_json::from_slice(&verified.message.payload)?;
    let scope = verified.scope.context("unsigned Darwin cleanup")?;
    ensure!(
        scope.scope().names_assignment(&request),
        "cleanup signature does not match its assignment"
    );
    let result = state.cleanup(&request, Some(&scope.scope().tenant)).await;
    let heartbeat = state.heartbeat();
    let subject = subjects::worker_heartbeat(heartbeat.provider, &heartbeat.worker_id);
    client.publish(subject, serde_json::to_vec(&heartbeat)?.into()).await?;
    reply(&client, &verified.message, &result).await
}

async fn terminal_receipt(client: Client, state: Arc<Assignments>, verified: VerifiedRequest) -> Result<()> {
    let query: TerminalQuery = serde_json::from_slice(&verified.message.payload)?;
    let scope = verified.scope.context("unsigned terminal status query")?;
    ensure!(
        scope.scope().tenant == query.tenant && &query.identity.target.worker_id == state.ledger.worker_id(),
        "terminal query scope mismatch"
    );
    let receipt = match &state.signer {
        Some(signer) => state
            .ledger
            .terminal_reason(&query)
            .await?
            .map(|reason| signer.sign(&query, reason))
            .transpose()?,
        None => None,
    };
    reply(&client, &verified.message, &receipt).await
}

pub async fn serve(
    client: Client,
    state: Arc<Assignments>,
    shutdown: impl Future<Output = std::io::Result<()>>,
) -> Result<()> {
    let worker = state.ledger.worker_id().clone();
    let provider = ProviderKind::DarwinVm;
    let mut leases = subscribe_verified(&client, subjects::worker_dispatch(provider, &worker)).await?;
    let mut terminal_status = subscribe_verified_context(&client, subjects::worker_terminal_status(&worker)).await?;
    let mut cleanups = subscribe_verified_context(&client, subjects::worker_cleanup(provider, &worker)).await?;
    let mut ops = subscribe_verified_context(
        &client,
        format!("sandbox.provider.{}.*.*", subjects::provider_token(provider)),
    )
    .await?;
    let config = AuthorityConfig::new(AuthorityMode::from_env(&SystemEnv)?);
    let mut deletes = subscribe_verified_context(&client, subjects::provider_native_snapshot_delete(provider)).await?;
    let stop = CancellationToken::new();
    let terminals = Terminals::new(client.clone())?;
    let holdings = state.clone();
    let host = LedgerAuthorityHost::new(state.ledger.clone(), move |request| {
        let holdings = holdings.clone();
        async move { Ok::<_, AuthorityHostError>(holdings.cleanup(&request, None).await) }
    })
    // Every attempt a restart lost is cleaned before serving and ends by its terminal receipt. A queued row here is a
    // lease this worker is expiring, which a lost report would end as failed.
    .without_loss_reports();
    let guard = AuthorityGuard::new(
        config,
        worker.clone(),
        Arc::new(NatsAuthorityOracle::new(client.clone(), worker.clone())),
        Arc::new(host),
    );
    client.flush().await?;
    let heartbeats = state.clone();
    spawn_heartbeat_loop(
        client.clone(),
        provider,
        worker,
        DEFAULT_HEARTBEAT_INTERVAL,
        stop.clone(),
        move || {
            let heartbeat = heartbeats.heartbeat();
            async move { heartbeat }
        },
    );
    let token = stop.clone();
    let guard_task = tokio::spawn(async move { guard.run(token).await });
    let mut expiration = tokio::time::interval(Duration::from_secs(1));
    let mut snapshot_expiration = tokio::time::interval(Duration::from_secs(60));
    let mut tasks = JoinSet::<Result<()>>::new();
    tokio::pin!(shutdown);
    let serving = loop {
        tokio::select! {
            result = &mut shutdown => break result.map_err(anyhow::Error::from),
            _ = snapshot_expiration.tick() => { if let Err(error) = state.expire_snapshots().await { tracing::warn!(%error, "native snapshot expiration failed"); } }
            request = deletes.next(), if tasks.len() < 256 => match request {
                Some(request) => { tasks.spawn(delete_snapshot(client.clone(), state.clone(), request)); }
                None => break Err(anyhow::anyhow!("native snapshot deletion subscription closed")),
            },
            _ = expiration.tick() => { if let Err(error) = state.expire().await { tracing::warn!(%error, "lease expiration failed"); } }
            request = leases.next(), if tasks.len() < 256 => match request {
                Some(request) => { tasks.spawn(dispatch(client.clone(), state.clone(), request)); }
                None => break Err(anyhow::anyhow!("dispatch subscription closed")),
            },
            request = terminal_status.next(), if tasks.len() < 256 => match request {
                Some(request) => { tasks.spawn(terminal_receipt(client.clone(), state.clone(), request)); }
                None => break Err(anyhow::anyhow!("terminal status subscription closed")),
            },
            request = cleanups.next() => match request {
                Some(request) => { tasks.spawn(cleanup(client.clone(), state.clone(), request)); }
                None => break Err(anyhow::anyhow!("cleanup subscription closed")),
            },
            request = ops.next(), if tasks.len() < 256 => match request {
                Some(request) => { tasks.spawn(operations::serve(client.clone(), state.clone(), terminals.clone(), request)); }
                None => break Err(anyhow::anyhow!("operation subscription closed")),
            },
            Some(completed) = tasks.join_next(), if !tasks.is_empty() => match completed {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::warn!(%error, "Darwin worker request failed"),
                Err(error) => tracing::error!(%error, "Darwin worker task failed"),
            }
        }
    };
    stop.cancel();
    state.shutdown.cancel();
    while tasks.join_next().await.is_some() {}
    guard_task.await?;
    state.cleanup_all().await?;
    serving
}
