//! One reserved Peer presentation, one owned Session invocation, one sealed reply.

use std::time::Duration;

use acp_nats::NatsJetStreamClient;
use acp_nats_agent::{AdmitAll, AgentSideNatsConnection};
use anyhow::{Result, anyhow, ensure};
use tokio::{sync::oneshot, task::LocalSet, time::timeout};
use trogon_peer::MessageId;
use trogon_peer_nats::PeerRpcClient;

use super::{TrustedPeerRun, TrustedPeerRunError, enroll_and_run};
use crate::{
    AcpTurn,
    acp_turn::{frame_prompt, frame_prompt_with_review},
    connector::{OnceMode, hold_sender_binding, run_attached_once_confirmed},
    constants::NO_REVIEW_REPLY,
    managed_prompt::ManagedPromptAgent,
    review_input::{ReviewDecision, await_review_choice, now_ms},
};

/// Enroll a one-turn worker with separate restricted ACP client and responder
/// connections. The owner supplies a single callback for its installed Session.
/// The callback receives only the exact framed prompt for the reserved message.
///
/// Signed review must use BeforePrompt. A decline or expiry skips the model.
/// This future owns the local ACP tasks. Await it inside the Session supervisor
/// so dropping the worker also drops the in-flight turn and responder.
pub async fn run_enrolled_once(
    rpc: &PeerRpcClient,
    client: async_nats::Client,
    responder: async_nats::Client,
    run: TrustedPeerRun,
    invoke: impl AsyncFnOnce(String) -> Result<String>,
) -> Result<(), TrustedPeerRunError> {
    run_once(rpc, client, responder, &run, invoke, &mut None).await
}

/// Reconcile an unconfirmed sender invocation inside its existing supervisor.
/// Only a failed owner callback can trigger recovery, after a confirmed
/// detach. The owner must verify the exact sealed completion without invoking
/// the model. ACP mismatches, denied acknowledgments and teardown failures
/// never take this path.
///
/// After a worker exits between sealed completion and acknowledgment, call
/// [`super::recover_enrolled_sender_once`] on a fresh enrollment instead of
/// retrying this invoke path.
pub async fn run_enrolled_sender_once(
    rpc: &PeerRpcClient,
    client: async_nats::Client,
    responder: async_nats::Client,
    mut run: TrustedPeerRun,
    invoke: impl AsyncFnOnce(String) -> Result<String>,
    confirm: impl AsyncFnOnce(String) -> Result<(), TrustedPeerRunError>,
) -> Result<(), TrustedPeerRunError> {
    if run.sender.is_none() || run.review.is_some() || run.assignment.is_some() {
        return Err(TrustedPeerRunError::Assignment);
    }
    let mut receipt = None;
    let mut unconfirmed = false;
    let result = run_once(
        rpc,
        client,
        responder,
        &run,
        async |frame| {
            let result = invoke(frame).await;
            unconfirmed = result.is_err();
            result
        },
        &mut receipt,
    )
    .await;
    if unconfirmed && result == Err(TrustedPeerRunError::Run) {
        let pin = receipt.ok_or(TrustedPeerRunError::Run)?;
        run.sender = None;
        return super::recovery::recover_enrolled_reply(rpc, run, pin, confirm).await;
    }
    result
}

async fn run_once(
    rpc: &PeerRpcClient,
    client: async_nats::Client,
    responder: async_nats::Client,
    run: &TrustedPeerRun,
    invoke: impl AsyncFnOnce(String) -> Result<String>,
    receipt: &mut Option<crate::ExpectedReply>,
) -> Result<(), TrustedPeerRunError> {
    run.check_one_shot()?;
    enroll_and_run(rpc, run, async |attachment| {
        *receipt = match &run.sender {
            Some(sender) => Some(sender.pin(rpc, &attachment).await?),
            None => None,
        };
        let mode = match (receipt.as_ref(), &run.assignment) {
            (Some(pin), None) => OnceMode::OwnedReply(pin),
            (None, Some(pin)) => OnceMode::ExpectedAssignment { pin },
            (None, None) => OnceMode::Unpinned,
            (Some(_), Some(_)) => return Err(TrustedPeerRunError::Assignment),
        };
        let mut invoke = Some(invoke);
        let mut shutdown = Ok(());
        let prompt = async |id: &str, text: &str| {
            let (frame, expires) = if let Some(review) = &run.review {
                match await_review_choice(&review.input, &review.scope, &attachment, id).await? {
                    ReviewDecision::Skipped => return Ok(NO_REVIEW_REPLY.to_owned()),
                    ReviewDecision::Focus(focus, deadline) => (frame_prompt_with_review(text, focus), Some(deadline)),
                }
            } else {
                (frame_prompt(text), None)
            };
            let invoke = invoke.take().ok_or_else(|| anyhow!("Session turn already spent"))?;
            let mut turn = AcpTurn::connect(client.clone(), run.acp_prefix.as_str(), run.session_id.as_str()).await?;
            let (send, receive) = oneshot::channel();
            let (reply, result) = oneshot::channel();
            let agent = ManagedPromptAgent::new(
                run.session_id.clone(),
                MessageId::new(id)?,
                responder.clone(),
                run.acp_prefix.clone(),
                frame.clone(),
                move |prompt| async move {
                    send.send(prompt).map_err(|_| ())?;
                    result.await.map_err(|_| ())
                },
            );
            let work = async {
                if let Some(deadline) = expires
                    && now_ms()? >= deadline
                {
                    return Ok(NO_REVIEW_REPLY.to_owned());
                }
                let owner = invoke_once(receive, reply, expires, invoke);
                confirmed_reply(owner, turn.prompt_framed(id, frame)).await
            };
            let (answer, stopped) = serve(run, responder.clone(), agent, work).await?;
            shutdown = stopped;
            Ok(answer)
        };
        run_attached_once_confirmed(rpc, &attachment, mode, prompt)
            .await
            .map_err(|_| TrustedPeerRunError::Run)?;
        if let Some(expected) = receipt.as_ref() {
            hold_sender_binding(rpc, &attachment, &expected.reviewer)
                .await
                .map_err(|_| TrustedPeerRunError::ReviewerShutdown)?;
        }
        shutdown
    })
    .await
}

async fn confirmed_reply(
    owner: impl Future<Output = Result<String>>,
    transport: impl Future<Output = Result<String>>,
) -> Result<String> {
    let (sealed, observed) = tokio::try_join!(owner, transport)?;
    ensure!(observed == sealed, "unconfirmed Session reply");
    Ok(sealed)
}

async fn invoke_once(
    prompt: oneshot::Receiver<String>,
    mut reply: oneshot::Sender<String>,
    expires: Option<u64>,
    invoke: impl AsyncFnOnce(String) -> Result<String>,
) -> Result<String> {
    let frame = prompt.await.map_err(|_| anyhow!("missing prompt"))?;
    if let Some(deadline) = expires {
        ensure!(now_ms()? < deadline, "review expired");
    }
    let sealed = tokio::select! {
        biased;
        () = reply.closed() => return Err(anyhow!("prompt cancelled")),
        result = invoke(frame) => result?,
    };
    reply.send(sealed.clone()).map_err(|_| anyhow!("prompt cancelled"))?;
    Ok(sealed)
}

// Keep the transport alive through the client's terminal response. Stopping
// at AgentHandler::prompt return would nack the command during reply delivery.
async fn serve(
    run: &TrustedPeerRun,
    responder: async_nats::Client,
    agent: ManagedPromptAgent,
    work: impl Future<Output = Result<String>>,
) -> Result<(String, Result<(), TrustedPeerRunError>)> {
    let (stop, shutdown) = oneshot::channel::<()>();
    let (ready, started) = oneshot::channel();
    let (_connection, serving) = AgentSideNatsConnection::with_jetstream_gated_until_ready(
        agent,
        AdmitAll,
        responder.clone(),
        NatsJetStreamClient::new(async_nats::jetstream::new(responder.clone())),
        run.acp_prefix.clone(),
        |task| {
            tokio::task::spawn_local(task);
        },
        async move {
            let _ = shutdown.await;
        },
        ready,
    );
    LocalSet::new()
        .run_until(async {
            tokio::pin!(serving);
            let result = tokio::select! {
                biased;
                _ = &mut serving => return Err(anyhow!("ACP responder stopped")),
                result = async {
                    timeout(Duration::from_secs(15), started).await??;
                    work.await
                } => result,
            };
            let _ = stop.send(());
            finish_responder(result, async {
                serving.await.map_err(|_| anyhow!("ACP responder shutdown failed"))?;
                responder.flush().await.map_err(|_| anyhow!("ACP flush failed"))
            })
            .await
        })
        .await
}

// Once the client has verified the terminal response against the sealed
// answer, a failed flush cannot invalidate that answer. Report cleanup
// separately after Peer delivery so it never triggers another model turn.
async fn finish_responder(
    result: Result<String>,
    stop: impl Future<Output = Result<()>>,
) -> Result<(String, Result<(), TrustedPeerRunError>)> {
    let mut stopped = Ok(());
    if !matches!(timeout(Duration::from_secs(5), stop).await, Ok(Ok(()))) {
        stopped = Err(TrustedPeerRunError::ResponderShutdown);
    }
    Ok((result?, stopped))
}

#[cfg(test)]
mod tests;
