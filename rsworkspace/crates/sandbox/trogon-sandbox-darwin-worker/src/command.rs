use anyhow::Result;
use async_nats::{Client, jetstream};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_actor_agent::ExecFrame;
use trogon_sandbox_contract::{ExecutionId, PollCommandRequest, RunCommandRequest, RunCommandResponse};
use trogon_sandbox_darwin_runtime::GuestControl;
use trogon_sandbox_protocol::{
    DETACHED_EXIT_POLL_FAILURES, DETACHED_EXIT_POLL_INTERVAL, await_detached_exit, publish_command_exit, subjects,
};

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
    let begin = std::sync::Mutex::new(None::<ExecutionId>);
    let result = guest
        .exec_with(request, |frame| {
            let js = &js;
            let begin = &begin;
            async move {
                match frame {
                    ExecFrame::Begin(info) => {
                        *begin.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(info.begin_execution_id);
                    }
                    ExecFrame::Chunk(chunk) => {
                        let subject = format!(
                            "sandbox.evidence.{}.{}",
                            lease.as_str(),
                            subjects::evidence_command_suffix(&chunk.execution_id)
                        );
                        js.publish(subject, serde_json::to_vec(&chunk)?.into()).await?.await?;
                    }
                    ExecFrame::Response(_) => {}
                }
                Ok(())
            }
        })
        .await;
    let begin = begin.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    match &result {
        Ok(RunCommandResponse::Started(started)) => {
            let poll = Arc::new(PollCommandRequest {
                lease_id: lease.clone(),
                execution_id: started.execution_id.clone(),
            });
            let guest = guest.clone();
            tokio::spawn(async move {
                let done = tokio::select! {
                    () = stop.cancelled() => None,
                    exit = await_detached_exit(|| guest.poll(&poll), DETACHED_EXIT_POLL_INTERVAL, DETACHED_EXIT_POLL_FAILURES) => exit.exit_code(),
                };
                if let Err(error) = publish_command_exit(&js, &poll.lease_id, &poll.execution_id, done).await {
                    tracing::warn!(%error, "detached command exit publication failed");
                }
            });
        }
        outcome => {
            if let Some(id) = begin {
                let code = match outcome {
                    Ok(RunCommandResponse::Completed(output)) => Some(output.exit_code),
                    _ => None,
                };
                publish_command_exit(&js, lease, &id, code).await?;
            }
        }
    }
    result
}
