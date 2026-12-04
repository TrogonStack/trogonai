use anyhow::Result;
use async_nats::{Client, jetstream};
use std::sync::{Mutex, PoisonError};
use tokio_util::sync::CancellationToken;
use trogon_sandbox_actor_agent::ExecFrame;
use trogon_sandbox_contract::{
    CommandExecution, CommandOutputChunk, ExecutionId, LeaseId, RunCommandRequest, RunCommandResponse,
};
use trogon_sandbox_darwin_runtime::{DetachedCommandStream, GuestControl};
use trogon_sandbox_protocol::{publish_command_exit, subjects};

pub async fn execute(
    client: &Client,
    guest: &GuestControl,
    request: &RunCommandRequest,
    stop: CancellationToken,
) -> Result<RunCommandResponse> {
    if !request.stream_output.is_enabled() {
        return guest.exec(request).await;
    }
    let js = jetstream::new(client.clone());
    let lease = &request.lease_id;
    if matches!(request.execution, CommandExecution::Detached { .. }) {
        let (result, stream) = guest.exec_detached_stream(request).await?;
        if let (RunCommandResponse::Started(started), Some(stream)) = (&result, stream) {
            tokio::spawn(follow_detached(
                stream,
                js,
                lease.clone(),
                started.execution_id.clone(),
                stop,
            ));
        }
        return Ok(result);
    }

    let begin = Mutex::new(None::<ExecutionId>);
    let result = guest
        .exec_with(request, |frame| {
            let js = &js;
            let begin = &begin;
            async move {
                match frame {
                    ExecFrame::Begin(info) => {
                        *begin.lock().unwrap_or_else(PoisonError::into_inner) = Some(info.begin_execution_id);
                    }
                    ExecFrame::Chunk(chunk) => {
                        publish_chunk(js, lease, &chunk).await?;
                    }
                    ExecFrame::Response(_) => {}
                }
                Ok(())
            }
        })
        .await;
    if let Some(id) = begin.into_inner().unwrap_or_else(PoisonError::into_inner) {
        let code = match &result {
            Ok(RunCommandResponse::Completed(output)) => Some(output.exit_code),
            _ => None,
        };
        publish_command_exit(&js, lease, &id, code).await?;
    }
    result
}

async fn follow_detached(
    stream: DetachedCommandStream,
    js: jetstream::Context,
    lease: LeaseId,
    execution: ExecutionId,
    stop: CancellationToken,
) {
    let done = tokio::select! {
        () = stop.cancelled() => None,
        result = stream.follow(|chunk| {
            let (js, lease) = (&js, &lease);
            async move { publish_chunk(js, lease, &chunk).await }
        }) => match result {
            Ok(output) => Some(output.exit_code),
            Err(_) => {
                tracing::warn!(lease_id = %lease, execution_id = %execution, "detached command output ended before its completion");
                None
            }
        },
    };
    if let Err(error) = publish_command_exit(&js, &lease, &execution, done).await {
        tracing::warn!(%error, "detached command exit publication failed");
    }
}

async fn publish_chunk(js: &jetstream::Context, lease: &LeaseId, chunk: &CommandOutputChunk) -> Result<()> {
    let subject = format!(
        "sandbox.evidence.{}.{}",
        lease.as_str(),
        subjects::evidence_command_suffix(&chunk.execution_id)
    );
    js.publish(subject, serde_json::to_vec(chunk)?.into()).await?.await?;
    Ok(())
}
