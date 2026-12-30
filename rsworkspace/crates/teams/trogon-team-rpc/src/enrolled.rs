//! Trusted Ready Session owner adapter for enrolled ACP Peer runs.
//!
//! Call [`run_enrolled_attached`] from the worker future passed to
//! `SessionWorker::supervise_owned_peer`. Enrollment fields and the ACP Session
//! ID come only from [`TrustedTeamSessionRuntime`]. Peer assignment text is
//! never consulted for identity.

mod assignment;
mod direct;
mod one_shot;
mod recovery;
#[cfg(test)]
mod tests;

use direct::Sender;
pub use direct::{DirectAssignment, DirectRecovery, HandoffRoute};
pub use one_shot::{run_enrolled_once, run_enrolled_sender_once};
pub use recovery::recover_enrolled_sender_once;

use std::future::Future;
use std::num::NonZeroU32;

use acp_nats::{AcpPrefix, AcpSessionId};
use async_trait::async_trait;
use trogon_peer::{
    CallerId, CollaborationRef, EnrollmentIdentity, InstallationId, MessageId, NativeSessionId, PeerDisplayName,
    PeerId, PeerValueError, TenantId, TrustedPeerOwner,
};
use trogon_peer_nats::PeerRpcClient;
use trogon_team_nats::TrustedTeamSessionRuntime;
use trogonai_proto::peers::v1alpha1::{AttachmentRef, DetachRequest, EnrollRequest, EnrollResponse};
use trogonai_proto::teams::{ProjectId, TeamId};
use uuid::Uuid;

use crate::connector::{ExpectedAssignment, ExpectedReply, OnceMode, run_attached_once_confirmed};
use crate::{AcpTurn, InputRpcClient, ReviewPromptStrategy, ReviewScope, prompt_managed_turn, run_attached};

/// Fail-closed outcomes for a trusted enrolled Peer run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TrustedPeerRunError {
    #[error("invalid trusted team session or ACP target")]
    Assignment,
    #[error("managed enrollment denied or unavailable")]
    Enrollment,
    #[error("managed attachment missing or inconsistent")]
    Attachment,
    #[error("acp session bind failed")]
    AcpBind,
    #[error("the managed reply was already acknowledged")]
    ReplyAcknowledged,
    #[error("managed peer run failed")]
    Run,
    #[error("peer delivery confirmed but ACP responder shutdown was not confirmed")]
    ResponderShutdown,
    #[error("reply acknowledged but reviewer shutdown could not be confirmed")]
    ReviewerShutdown,
    #[error("cannot detach managed peer")]
    Detach,
}

#[derive(Clone)]
struct Review {
    input: InputRpcClient,
    scope: ReviewScope,
    strategy: ReviewPromptStrategy,
}

impl std::fmt::Debug for Review {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Review")
            .field("strategy", &self.strategy)
            .finish_non_exhaustive()
    }
}

/// One enrolled ACP Peer run under a trusted Ready Session mapping.
#[derive(Debug, Clone)]
pub struct TrustedPeerRun {
    identity: EnrollmentIdentity,
    collaboration: CollaborationRef,
    acp_prefix: AcpPrefix,
    session_id: AcpSessionId,
    max_turns: NonZeroU32,
    team: TeamId,
    review: Option<Review>,
    /// Opt-in sender pin for [`run_enrolled_once`] only: consume the managed
    /// reply to this original from the named reviewer.
    sender: Option<Sender>,
    /// Opt-in receiver pin: consume only an original from the trusted sender.
    assignment: Option<ExpectedAssignment>,
}

impl TrustedPeerRun {
    /// Validate the trusted mapping and ACP bind targets before any network I/O.
    pub fn new(
        assignment: TrustedTeamSessionRuntime,
        acp_prefix: impl Into<String>,
        max_turns: NonZeroU32,
    ) -> Result<Self, TrustedPeerRunError> {
        assignment.validate().map_err(|_| TrustedPeerRunError::Assignment)?;
        let identity = enrollment_identity(&assignment).map_err(|_| TrustedPeerRunError::Assignment)?;
        let collaboration =
            CollaborationRef::new(assignment.collaboration_ref).map_err(|_| TrustedPeerRunError::Assignment)?;
        let acp_prefix = AcpPrefix::new(acp_prefix).map_err(|_| TrustedPeerRunError::Assignment)?;
        let session_id =
            AcpSessionId::new(&assignment.native_session_id).map_err(|_| TrustedPeerRunError::Assignment)?;
        Ok(Self {
            identity,
            collaboration,
            acp_prefix,
            session_id,
            max_turns,
            team: TeamId {
                value: Some(assignment.team_id),
            },
            review: None,
            sender: None,
            assignment: None,
        })
    }

    /// Opt in to signed review with the Ready owner's project and restricted
    /// input client. The Team is fixed by the enrolled Session mapping.
    /// Compatible with an [`ExpectedAssignment`] pin only for [`ReviewPromptStrategy::BeforePrompt`].
    pub fn with_review(
        mut self,
        input: InputRpcClient,
        project: ProjectId,
        strategy: ReviewPromptStrategy,
    ) -> Result<Self, TrustedPeerRunError> {
        if self.sender.is_some() || (self.assignment.is_some() && strategy != ReviewPromptStrategy::BeforePrompt) {
            return Err(TrustedPeerRunError::Assignment);
        }
        let scope = self.review_scope(project)?;
        self.review = Some(Review { input, scope, strategy });
        Ok(self)
    }

    /// Opt in to a sender one-turn consumer pinned to the managed reply for
    /// `original` from `reviewer`. Only [`run_enrolled_once`] honors this pin;
    /// it is incompatible with signed review and with the sender reviewing itself.
    pub fn with_expected_reply(self, original: MessageId, reviewer: PeerId) -> Result<Self, TrustedPeerRunError> {
        self.with_sender(Sender::Accepted(ExpectedReply { original, reviewer }))
    }

    /// Send the assignment and consume its reply on the same verified attachment.
    pub fn with_direct_assignment(self, assignment: DirectAssignment) -> Result<Self, TrustedPeerRunError> {
        assignment.require_scope(&self)?;
        self.with_sender(Sender::Direct(assignment))
    }

    /// Opt in to a one-turn receiver pinned to an original from the trusted
    /// sender. Compatible with [`ReviewPromptStrategy::BeforePrompt`] and with
    /// autonomous [`run_enrolled_attached`]; exclusive with a direct sender pin.
    pub fn with_expected_assignment(mut self, expected: ExpectedAssignment) -> Result<Self, TrustedPeerRunError> {
        expected.require_scope(&self)?;
        if self.sender.is_some()
            || self.assignment.is_some()
            || self.max_turns != NonZeroU32::MIN
            || &expected.sender == self.identity.peer_id()
            || self
                .review
                .as_ref()
                .is_some_and(|r| r.strategy != ReviewPromptStrategy::BeforePrompt)
        {
            return Err(TrustedPeerRunError::Assignment);
        }
        self.assignment = Some(expected);
        Ok(self)
    }

    fn with_sender(mut self, sender: Sender) -> Result<Self, TrustedPeerRunError> {
        if self.review.is_some()
            || self.sender.is_some()
            || self.assignment.is_some()
            || self.max_turns != NonZeroU32::MIN
            || sender.reviewer() == self.identity.peer_id()
        {
            return Err(TrustedPeerRunError::Assignment);
        }
        self.sender = Some(sender);
        Ok(self)
    }

    fn check_one_shot(&self) -> Result<(), TrustedPeerRunError> {
        if self.max_turns != NonZeroU32::MIN
            || self
                .review
                .as_ref()
                .is_some_and(|r| r.strategy != ReviewPromptStrategy::BeforePrompt)
        {
            return Err(TrustedPeerRunError::Assignment);
        }
        // Check the dedicated stream namespace before spending a reservation.
        crate::AcpClientPermissions::for_assigned_session(&self.acp_prefix, &self.session_id, None)
            .map(|_| ())
            .map_err(|_| TrustedPeerRunError::Assignment)
    }

    fn review_scope(&self, project: ProjectId) -> Result<ReviewScope, TrustedPeerRunError> {
        let id = project.value.as_str();
        if id.is_empty() || id.trim() != id || id.len() > 128 || id.chars().any(char::is_control) {
            return Err(TrustedPeerRunError::Assignment);
        }
        Ok(ReviewScope {
            project,
            team: self.team.clone(),
        })
    }
}

/// Enroll from the trusted mapping, bind ACP, run attached turns, then detach.
///
/// Dropping this future (for example when `TeamBinding::supervise` withdraws
/// ownership) drops the local ACP client proxy via `AbortOnDrop` and does not
/// confirm Peer detach. Ordinary completion always attempts detach before
/// returning, and a detach failure takes precedence over the run outcome. Do not
/// `tokio::spawn` this future or the enclosed ACP work: a detached task can
/// outlive the Session owner.
///
/// Use this inside the `PeerRpcClient` callback from
/// `SessionWorker::supervise_owned_peer` with a deployment-supplied authenticated
/// ACP client. Keep the owner's storage credentials out of that callback.
pub async fn run_enrolled_attached(
    rpc: &PeerRpcClient,
    acp: async_nats::Client,
    run: TrustedPeerRun,
) -> Result<(), TrustedPeerRunError> {
    if run.sender.is_some() {
        return Err(TrustedPeerRunError::Assignment);
    }
    if run.assignment.is_some() {
        run.check_one_shot()?;
    }
    enroll_and_run(rpc, &run, async |attachment| {
        let mut turn = AcpTurn::connect(acp, run.acp_prefix.as_str(), run.session_id.as_str())
            .await
            .map_err(|_| TrustedPeerRunError::AcpBind)?;
        let prompt = async |id: &str, text: &str| {
            let review = run.review.as_ref().map(|r| (&r.input, &r.scope, r.strategy));
            prompt_managed_turn(&mut turn, &attachment, id, text, review).await
        };
        match &run.assignment {
            Some(expected) => {
                run_attached_once_confirmed(rpc, &attachment, OnceMode::ExpectedAssignment { pin: expected }, prompt)
                    .await
                    .map_err(|_| TrustedPeerRunError::Run)
            }
            None => run_attached(rpc, &attachment, run.max_turns, prompt)
                .await
                .map_err(|_| TrustedPeerRunError::Run),
        }
    })
    .await
}

fn enrollment_identity(assignment: &TrustedTeamSessionRuntime) -> Result<EnrollmentIdentity, PeerValueError> {
    let tenant = TenantId::new(&assignment.tenant_id)?;
    let caller = CallerId::new(&assignment.caller_id)?;
    PeerDisplayName::new(caller.as_str())?;
    Ok(EnrollmentIdentity::new(
        TrustedPeerOwner::new(tenant, caller),
        InstallationId::new(&assignment.installation_id)?,
        NativeSessionId::new(&assignment.native_session_id)?,
    ))
}

fn enroll_request(run: &TrustedPeerRun) -> EnrollRequest {
    EnrollRequest {
        installation_id: Some(run.identity.installation().as_str().to_owned()),
        native_session_id: Some(run.identity.native_session().as_str().to_owned()),
        collaboration_ref: Some(run.collaboration.as_str().to_owned()),
        connector_id: Some(Uuid::new_v4().simple().to_string()),
        display_name: Some(run.identity.owner().caller().as_str().to_owned()),
    }
}

fn require_attachment(
    expected_peer: &PeerId,
    request: &EnrollRequest,
    enrollment: &EnrollResponse,
) -> Result<AttachmentRef, TrustedPeerRunError> {
    let expected_connector = request
        .connector_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or(TrustedPeerRunError::Attachment)?;
    let attachment = enrollment
        .attachment
        .attachment_ref
        .as_option()
        .ok_or(TrustedPeerRunError::Attachment)?;
    if attachment.peer_id.as_deref() != Some(expected_peer.as_str()) || enrollment.peer_id != attachment.peer_id {
        return Err(TrustedPeerRunError::Attachment);
    }
    if attachment.connector_id.as_deref() != Some(expected_connector) {
        return Err(TrustedPeerRunError::Attachment);
    }
    if !attachment.generation.is_some_and(|generation| generation > 0) {
        return Err(TrustedPeerRunError::Attachment);
    }
    Ok(attachment.clone())
}

fn finish(
    run: Result<(), TrustedPeerRunError>,
    detach: Result<(), TrustedPeerRunError>,
) -> Result<(), TrustedPeerRunError> {
    match (run, detach) {
        (Ok(()), Ok(())) => Ok(()),
        (_, Err(error)) => Err(error),
        (Err(error), Ok(())) => Err(error),
    }
}

#[async_trait]
trait PeerAttachmentRpc: Send + Sync {
    async fn enroll(&self, request: &EnrollRequest) -> Result<EnrollResponse, TrustedPeerRunError>;

    async fn detach(&self, attachment: &AttachmentRef) -> Result<(), TrustedPeerRunError>;
}

#[async_trait]
impl PeerAttachmentRpc for PeerRpcClient {
    async fn enroll(&self, request: &EnrollRequest) -> Result<EnrollResponse, TrustedPeerRunError> {
        PeerRpcClient::enroll(self, request)
            .await
            .map_err(|_| TrustedPeerRunError::Enrollment)
    }

    async fn detach(&self, attachment: &AttachmentRef) -> Result<(), TrustedPeerRunError> {
        // PeerRpcClient::detach surfaces negative gRPC replies as Err via
        // decode_reply; DetachResponse itself carries no success flag.
        PeerRpcClient::detach(
            self,
            &DetachRequest {
                attachment_ref: attachment.clone().into(),
            },
        )
        .await
        .map_err(|_| TrustedPeerRunError::Detach)
        .map(|_| ())
    }
}

async fn enroll_and_run<R, F, Fut>(rpc: &R, run: &TrustedPeerRun, work: F) -> Result<(), TrustedPeerRunError>
where
    R: PeerAttachmentRpc,
    F: FnOnce(AttachmentRef) -> Fut,
    Fut: Future<Output = Result<(), TrustedPeerRunError>>,
{
    let request = enroll_request(run);
    let enrollment = rpc.enroll(&request).await?;
    let attachment = require_attachment(run.identity.peer_id(), &request, &enrollment)?;
    let outcome = work(attachment.clone()).await;
    let detach = rpc.detach(&attachment).await;
    finish(outcome, detach)
}
