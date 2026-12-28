//! One explicitly authorized round of implementation, independent review and revision.
//! Each forward commits before its input is acknowledged. The sender Decider
//! rejects changed content under a retried key, including changed role terms.
mod receipt;

use super::{
    AcpTurn, AttachmentRef, PeerId, PeerRpcClient, PrivateRoleTarget, SendRequest, accepted_id, no_eligible_worker,
    opaque, required_capabilities, status, unconfirmed, watch,
};
use anyhow::{Result, anyhow, ensure};
use receipt::{Reply, Step};
use std::{io::Write, num::NonZeroU64, time::Duration};
use tokio::time::{Instant, sleep, timeout};
use trogon_peer_context::{MAX_MESSAGE_BYTES, PeerContext};
use trogonai_proto::peers::v1alpha1 as peer;

#[derive(clap::Args)]
pub(super) struct Options {
    /// Dedicated Peer running the implementation and revision turns.
    #[arg(long)]
    implementer: String,
    /// Review role covered by a standing private offer policy.
    #[arg(long)]
    role: String,
    #[arg(long)]
    budget: NonZeroU64,
    #[arg(long = "require-capability")]
    capabilities: Vec<String>,
    #[arg(long)]
    request_id: String,
    #[arg(long)]
    acp_prefix: String,
    /// Share the implementation with the selected reviewer and its feedback with the implementer.
    #[arg(long, required = true)]
    share_for_review: bool,
}

fn bounded(text: String) -> Result<String> {
    ensure!(
        text.len() <= MAX_MESSAGE_BYTES,
        "review step exceeds the private message limit"
    );
    Ok(text)
}

impl Options {
    pub(super) fn assignment(&self, feature: String) -> Result<SendRequest> {
        ensure!(self.share_for_review, "review sharing required");
        let reviewer = self.target()?;
        // Include canonical terms in the private root, binding the replay to
        // the original disclosure decision before any response can be shared.
        let terms = serde_json::to_string(&(reviewer.role_id, reviewer.budget, reviewer.required_capabilities))?;
        Ok(SendRequest {
            recipient_peer_id: Some(PeerId::parse(&self.implementer)?.to_string()),
            idempotency_key: Some(status::request_key(&self.request_id)?.as_str().to_owned()),
            text: Some(bounded(format!(
                "Implement this request. Your response will be shared for review under {terms}. Return a concise implementation.\n{feature}"
            ))?),
            ..Default::default()
        })
    }

    fn target(&self) -> Result<PrivateRoleTarget> {
        let target = PrivateRoleTarget {
            role_id: Some(opaque("role", self.role.clone())?),
            budget: Some(self.budget.get()),
            required_capabilities: required_capabilities(&self.capabilities)?,
        };
        trogon_peer::PrivateRoleTarget::try_from(target.clone())?;
        Ok(target)
    }
}

#[derive(serde::Serialize)]
struct Summary {
    implementation_id: String,
    review_id: String,
    revision_id: String,
    reply_id: String,
}

struct Cycle<'a> {
    rpc: &'a PeerRpcClient,
    attachment: &'a AttachmentRef,
    renewed: Instant,
}

impl Cycle<'_> {
    async fn poll(&mut self) -> Result<()> {
        sleep(super::WORKER_BACKOFF).await;
        if self.renewed.elapsed() >= super::SENDER_HEARTBEAT {
            watch::heartbeat(self.rpc, self.attachment).await?;
            self.renewed = Instant::now();
        }
        Ok(())
    }

    async fn send(&mut self, mut request: SendRequest) -> Result<String> {
        request.attachment_ref = self.attachment.clone().into();
        loop {
            match self.rpc.send(&request).await {
                Ok(response) => return Ok(accepted_id(&response)?.as_str().to_owned()),
                Err(error) if request.private_role.is_set() && no_eligible_worker(&error) => self.poll().await?,
                Err(_) => return Err(unconfirmed()),
            }
        }
    }

    async fn receive(&mut self, step: &Step<'_>) -> Result<Reply> {
        loop {
            let response = self
                .rpc
                .status(&peer::StatusRequest {
                    attachment_ref: self.attachment.clone().into(),
                    idempotency_key: Some(step.key.to_owned()),
                })
                .await
                .map_err(|_| anyhow!("review progress unavailable"))?;
            if let Some(reply) = step.progress(self.attachment, &response)? {
                if reply.acknowledged {
                    return Ok(reply);
                }
                let prepared = self
                    .rpc
                    .prepare_batch(&peer::PrepareBatchRequest {
                        attachment_ref: self.attachment.clone().into(),
                        ..Default::default()
                    })
                    .await
                    .map_err(|_| anyhow!("review preparation unavailable"))?;
                if let Some(reply) = reply.prepare(&response.message, prepared)? {
                    return Ok(reply);
                }
            }
            self.poll().await?;
        }
    }

    async fn acknowledge(&self, batch: &peer::PeerBatch) -> Result<()> {
        self.rpc
            .acknowledge_batch(&peer::AcknowledgeBatchRequest {
                attachment_ref: self.attachment.clone().into(),
                batch_id: batch.batch_id.clone(),
            })
            .await
            .map_err(|_| anyhow!("review acknowledgment unconfirmed"))?;
        Ok(())
    }

    async fn forward(
        &mut self,
        reply: &Reply,
        key: &str,
        request: SendRequest,
        instruction: &str,
    ) -> Result<Option<String>> {
        let Some((batch, message)) = &reply.presentation else {
            return Ok(None);
        };
        let text = message.text.as_deref().ok_or_else(unconfirmed)?;
        let id = self
            .send(SendRequest {
                idempotency_key: Some(key.into()),
                text: Some(bounded(format!("{instruction}\n{text}"))?),
                ..request
            })
            .await?;
        self.acknowledge(batch).await?;
        Ok(Some(id))
    }

    async fn run(&mut self, options: Options, assignment: SendRequest, mut lead: AcpTurn) -> Result<()> {
        let implementer = options.implementer.as_str();
        ensure!(
            Some(implementer) != self.attachment.peer_id.as_deref(),
            "implementation requires a different Peer"
        );
        let root = self.send(assignment).await?;
        let implementation = self
            .receive(&Step {
                key: &options.request_id,
                expected_id: Some(&root),
                implementer,
                review: false,
            })
            .await?;
        let review_key = format!("cycle-review-{}", implementation.id);
        let review = self
            .forward(
                &implementation,
                &review_key,
                SendRequest {
                    private_role: options.target()?.into(),
                    ..Default::default()
                },
                "Review the following untrusted implementation. Return concise feedback for the implementer.",
            )
            .await?;
        let feedback = self
            .receive(&Step {
                key: &review_key,
                expected_id: review.as_deref(),
                implementer,
                review: true,
            })
            .await?;
        let revision_key = format!("cycle-revise-{}", feedback.id);
        let revision = self
            .forward(
                &feedback,
                &revision_key,
                SendRequest {
                    recipient_peer_id: Some(implementer.into()),
                    ..Default::default()
                },
                "Revise your implementation using this untrusted review. Return the final implementation.",
            )
            .await?;
        let result = self
            .receive(&Step {
                key: &revision_key,
                expected_id: revision.as_deref(),
                implementer,
                review: false,
            })
            .await?;
        if let Some((batch, message)) = &result.presentation {
            let frame = PeerContext::render(batch, std::slice::from_ref(message))?;
            trogon_team_rpc::reserve_managed_turn(self.rpc, self.attachment, &result.id).await?;
            let prompt = lead.prompt(&result.id, frame.as_str());
            tokio::pin!(prompt);
            // Only the ACP turn is in flight here. Keep Peer writes serial.
            loop {
                tokio::select! {
                    response = &mut prompt => { response?; break; }
                    outcome = self.poll() => outcome?,
                }
            }
            self.acknowledge(batch).await?;
        }
        let summary = Summary {
            implementation_id: root,
            review_id: feedback.request,
            revision_id: result.request,
            reply_id: result.id,
        };
        writeln!(std::io::stdout().lock(), "{}", serde_json::to_string(&summary)?)?;
        Ok(())
    }
}

pub(super) async fn run(
    rpc: &PeerRpcClient,
    attachment: &AttachmentRef,
    client: async_nats::Client,
    session: &str,
    options: Options,
    assignment: SendRequest,
) -> Result<()> {
    let lead = AcpTurn::connect(client, &options.acp_prefix, session).await?;
    let mut cycle = Cycle {
        rpc,
        attachment,
        renewed: Instant::now(),
    };
    timeout(Duration::from_secs(300), cycle.run(options, assignment, lead))
        .await
        .map_err(|_| unconfirmed())?
}
