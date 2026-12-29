//! Opt-in worker client for TeamInputService review choices.
//!
//! Opens a fixed single-choice request and polls until a terminal state.
//! Only owner configuration selects how to collect review input.

#[cfg(test)]
mod tests;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail, ensure};
use tokio::time::{Instant, sleep_until};
use trogonai_proto::peers::v1alpha1::AttachmentRef;
use trogonai_proto::teams::{GetSessionInputRequest, ProjectId, RequestSessionInputRequest, SessionInput, TeamId};

use crate::{AcpTurn, InputRpcClient, ReviewFocus};

/// Fixed non-model reply when the person declined or the request expired.
pub(crate) const NO_REVIEW_REPLY: &str = "No review ran because the signed review choice was declined or expired.";

const REVIEW_POLL: Duration = Duration::from_secs(1);
/// Local bound for waiting on a signed choice. Host `expires_at_ms` can end sooner.
const REVIEW_WAIT: Duration = Duration::from_secs(35);

/// How a signed review choice is applied to one managed ACP prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewPromptStrategy {
    /// Require a terminal signed choice before the model prompt.
    BeforePrompt,
    /// Permit one closed-form elicitation during the prompt.
    OnDemand,
}

/// Project and Team scope for worker GetSessionInput reads.
#[derive(Clone, Debug)]
pub struct ReviewScope {
    pub project: ProjectId,
    pub team: TeamId,
}

/// Terminal outcome of a packaged review choice for one reserved turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReviewDecision {
    Focus(ReviewFocus, u64),
    Skipped,
}

/// Validated fields from a SessionInput response used for closed binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SessionInputView<'a> {
    pub request_id: &'a str,
    pub handoff_id: &'a str,
    pub revision: u64,
    pub expires_at_ms: u64,
    pub state: &'a str,
    pub choice: Option<&'a str>,
}

/// Prompt one managed turn, optionally collecting a signed review choice first.
///
/// Decline and expiry never grant tools or weaken approval. They either return
/// a fixed reply (before-prompt) or omit focus (on-demand). Failures stay
/// fail-closed; there is no automatic permissive fallback.
pub async fn prompt_managed_turn(
    turn: &mut AcpTurn,
    attachment: &AttachmentRef,
    message_id: &str,
    text: &str,
    review: Option<(&InputRpcClient, &ReviewScope, ReviewPromptStrategy)>,
) -> Result<String> {
    let Some((input, scope, strategy)) = review else {
        return turn.prompt(message_id, text).await;
    };
    match strategy {
        ReviewPromptStrategy::OnDemand => {
            turn.prompt_with_elicitation(message_id, text, async {
                match await_review_choice(input, scope, attachment, message_id).await? {
                    ReviewDecision::Focus(focus, deadline) if now_ms()? < deadline => Ok(Some(focus)),
                    _ => Ok(None),
                }
            })
            .await
        }
        ReviewPromptStrategy::BeforePrompt => match await_review_choice(input, scope, attachment, message_id).await? {
            ReviewDecision::Skipped => Ok(NO_REVIEW_REPLY.to_owned()),
            ReviewDecision::Focus(focus, deadline) => {
                if now_ms()? >= deadline {
                    return Ok(NO_REVIEW_REPLY.to_owned());
                }
                turn.prompt_with_review(message_id, text, focus).await
            }
        },
    }
}

/// Open the fixed review choice for this handoff and wait for a terminal answer.
///
/// Decline and expiry return [`ReviewDecision::Skipped`] without prompting.
/// Denied RPCs, withdrawn requests, stale views, bad IDs, unrecognized status
/// and local timeout fail closed.
pub(crate) async fn await_review_choice(
    input: &InputRpcClient,
    scope: &ReviewScope,
    attachment: &AttachmentRef,
    handoff_id: &str,
) -> Result<ReviewDecision> {
    let proof = attachment_proof(attachment)?;
    let opened = input
        .request_session_input(&RequestSessionInputRequest {
            handoff_id: Some(handoff_id.to_owned()),
            peer_id: Some(proof.peer_id.clone()),
            connector_id: Some(proof.connector_id.clone()),
            generation: Some(proof.generation),
        })
        .await
        .map_err(|_| anyhow!("review input request denied or unavailable"))?;
    ensure!(opened.input.is_set(), "missing session input");
    let view = session_input_view(&opened.input)?;
    let request_id = bind_open(view, handoff_id)?.to_owned();
    // Always verify the configured project and Team on Get before using a choice.
    let expires = view.expires_at_ms;

    let deadline = Instant::now() + REVIEW_WAIT;
    loop {
        if Instant::now() >= deadline {
            bail!("review input timed out");
        }
        let observed = tokio::time::timeout_at(
            deadline,
            input.get_session_input(&GetSessionInputRequest {
                project_id: scope.project.clone().into(),
                team_id: scope.team.clone().into(),
                handoff_id: Some(handoff_id.to_owned()),
                peer_id: Some(proof.peer_id.clone()),
                connector_id: Some(proof.connector_id.clone()),
                generation: Some(proof.generation),
            }),
        )
        .await
        .map_err(|_| anyhow!("review input timed out"))?
        .map_err(|_| anyhow!("review input read denied or unavailable"))?;
        ensure!(observed.input.is_set(), "missing session input");
        let view = session_input_view(&observed.input)?;
        ensure!(expires == view.expires_at_ms, "changed review expiry");
        if let Some(decision) = classify_terminal(view, handoff_id, &request_id, now_ms()?)? {
            return Ok(decision);
        }
        sleep_until(deadline.min(Instant::now() + REVIEW_POLL)).await;
    }
}

struct AttachmentProof {
    peer_id: String,
    connector_id: String,
    generation: u64,
}

fn attachment_proof(attachment: &AttachmentRef) -> Result<AttachmentProof> {
    let peer_id = attachment
        .peer_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("missing peer ID"))?
        .to_owned();
    let connector_id = attachment
        .connector_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("missing connector ID"))?
        .to_owned();
    let generation = attachment
        .generation
        .filter(|value| *value > 0)
        .ok_or_else(|| anyhow!("missing attachment generation"))?;
    Ok(AttachmentProof {
        peer_id,
        connector_id,
        generation,
    })
}

fn session_input_view(input: &SessionInput) -> Result<SessionInputView<'_>> {
    Ok(SessionInputView {
        request_id: input
            .request_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("invalid review request ID"))?,
        handoff_id: input
            .handoff_id
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("invalid review handoff"))?,
        revision: input
            .revision
            .filter(|value| *value > 0)
            .ok_or_else(|| anyhow!("invalid review revision"))?,
        expires_at_ms: input
            .expires_at_ms
            .filter(|value| *value > 0)
            .ok_or_else(|| anyhow!("invalid review expiry"))?,
        state: input
            .state
            .as_deref()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("unrecognized review status"))?,
        choice: input.choice.as_deref().filter(|value| !value.is_empty()),
    })
}

fn bind_open<'a>(input: SessionInputView<'a>, handoff_id: &str) -> Result<&'a str> {
    ensure!(input.handoff_id == handoff_id, "stale review handoff");
    Ok(input.request_id)
}

/// Map a validated SessionInput view to a terminal decision.
///
/// `Ok(None)` means the request is still pending before the exclusive deadline.
fn classify_terminal(
    input: SessionInputView<'_>,
    handoff_id: &str,
    request_id: &str,
    now_ms: u64,
) -> Result<Option<ReviewDecision>> {
    ensure!(input.request_id == request_id, "stale review response");
    ensure!(input.handoff_id == handoff_id, "stale review handoff");
    ensure!(
        match input.state {
            "pending" => input.revision == 1,
            "expired" => matches!(input.revision, 1 | 2),
            _ => input.revision == 2,
        },
        "invalid review revision"
    );
    match input.state {
        "pending" => {
            if input.expires_at_ms <= now_ms {
                return Ok(Some(ReviewDecision::Skipped));
            }
            ensure!(input.choice.is_none(), "stale review response");
            Ok(None)
        }
        "declined" | "expired" => {
            ensure!(input.choice.is_none(), "stale review response");
            Ok(Some(ReviewDecision::Skipped))
        }
        "answered" => {
            let choice = input.choice.ok_or_else(|| anyhow!("missing review choice"))?;
            let focus = ReviewFocus::parse(choice).ok_or_else(|| anyhow!("unrecognized review choice"))?;
            if input.expires_at_ms <= now_ms {
                return Ok(Some(ReviewDecision::Skipped));
            }
            Ok(Some(ReviewDecision::Focus(focus, input.expires_at_ms)))
        }
        "withdrawn" => bail!("review input withdrawn"),
        _ => bail!("unrecognized review status"),
    }
}

pub(crate) fn now_ms() -> Result<u64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| anyhow!("invalid host clock"))?
        .as_millis();
    u64::try_from(millis).map_err(|_| anyhow!("invalid host clock"))
}
