//! Minting terminal authority, and the one door a request goes through.

use async_trait::async_trait;

use crate::attention::ActorRole;
use crate::authority::{
    AllowedControls, AuthorityClaim, AuthorityGeneration, AuthorityGrant, HolderProof, InvalidAuthorityGrantError,
    Principal, ProcessOwner, RepeatedProbeAuthority,
};
use crate::input::ClosePolicy;
use crate::protocol::ProtocolCapabilities;
use crate::request::{ActionRequest, StartPersistence};
use crate::result::ActionOutcome;
use crate::shell::Backend;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_types::SessionId;

use crate::constants::PROOF_ATTEMPTS;

/// Where the bytes proving a grant is somebody's come from.
///
/// Whoever mints authority brings the entropy with them.
pub trait ProofSource {
    /// Thirty two bytes nobody else can guess.
    fn proof_bytes(&mut self) -> [u8; 32];
}

/// Facts a caller has already decided a terminal may be opened under.
///
/// Here the eight that say whose the session is are a [`Principal`], which cannot be built out
/// of text that is not the text it claims to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityPreparation {
    /// Whose the session is.
    pub principal: Principal,
    /// Which side of the session holds it.
    pub actor: ActorRole,
    /// What it may do.
    pub controls: AllowedControls,
    /// The probes it may run over and over.
    pub repeated_probes: Vec<RepeatedProbeAuthority>,
}

/// Authority that could not be minted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum UnmintableAuthorityError {
    /// The facts do not add up to a grant.
    #[error(transparent)]
    Grant(#[from] InvalidAuthorityGrantError),
    /// Nothing that could stand as proof came back.
    #[error("proof of a grant is bytes nobody else can guess")]
    NoProof,
}

/// The name [`UnmintableAuthorityError`] had before every error type ended in `Error`.
pub type UnmintableAuthority = UnmintableAuthorityError;

/// Mints the authority a terminal session is opened and kept alive under.
///
/// The grant is always the first of its line: a session that has just been
/// opened has been handed over to nobody.
///
/// # Errors
///
/// [`UnmintableAuthorityError`] when the facts do not add up to a grant, when the
/// grant cannot be held the way it was asked to be held, or when the entropy
/// source answers nothing that can stand as proof.
pub fn mint_start_persistence(
    entropy: &mut impl ProofSource,
    preparation: AuthorityPreparation,
) -> Result<StartPersistence, UnmintableAuthorityError> {
    let proof = (0..PROOF_ATTEMPTS)
        .find_map(|_| HolderProof::new(entropy.proof_bytes()).ok())
        .ok_or(UnmintableAuthorityError::NoProof)?;
    start_persistence_with(preparation, proof)
}

/// The part of minting that does not need entropy, so that every refusal it
/// can make is one a test can reach.
fn start_persistence_with(
    preparation: AuthorityPreparation,
    proof: HolderProof,
) -> Result<StartPersistence, UnmintableAuthorityError> {
    let grant = AuthorityGrant::new(
        preparation.principal,
        preparation.actor,
        preparation.controls,
        AuthorityGeneration::first(),
        preparation.repeated_probes,
    )?;
    Ok(StartPersistence::new(grant, proof))
}

/// A claim, together with what the grant behind it allows.
///
/// Here what it owns is not worth a name; what is worth a name is that the controls travel
/// beside the claim, since a claim on its own does not say what it may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldClaim {
    claim: AuthorityClaim,
    controls: AllowedControls,
}

impl HeldClaim {
    /// A claim and its controls, if the controls allow anything at all.
    ///
    /// # Errors
    ///
    /// [`InvalidAuthorityGrantError::NoControls`] when the claim would allow
    /// nothing, which is not a claim worth holding.
    pub fn new(claim: AuthorityClaim, controls: AllowedControls) -> Result<Self, InvalidAuthorityGrantError> {
        if controls.any() {
            Ok(Self { claim, controls })
        } else {
            Err(InvalidAuthorityGrantError::NoControls)
        }
    }

    /// What is presented.
    #[must_use]
    pub const fn claim(&self) -> &AuthorityClaim {
        &self.claim
    }

    /// What it allows.
    #[must_use]
    pub const fn controls(&self) -> AllowedControls {
        self.controls
    }
}

/// A request that shows no authority for what it asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("every terminal action is taken under authority, and this one shows none")]
pub struct MissingTerminalAuthorityError;

/// The name [`MissingTerminalAuthorityError`] had before every error type ended in `Error`.
pub type MissingTerminalAuthority = MissingTerminalAuthorityError;

impl ActionRequest {
    /// The authority shown for this action, when the action shows one.
    ///
    /// A start carries a grant rather than a claim, and a listing carries the
    /// catalogue's own, so neither has one of these.
    #[must_use]
    pub const fn claim(&self) -> Option<&AuthorityClaim> {
        match self {
            Self::Start(_) | Self::List(_) => None,
            Self::Read(request) => request.authority.as_ref(),
            Self::Screen(request) => request.authority.as_ref(),
            Self::Write(request) => request.authority.as_ref(),
            Self::Wait(request) => request.authority.as_ref(),
            Self::Inspect(request) => request.authority.as_ref(),
            Self::Resize(request) => request.authority.as_ref(),
            Self::Signal(request) => request.authority.as_ref(),
            Self::Close(request) => request.authority.as_ref(),
        }
    }

    /// The session this action's authority is for, when it names one.
    #[must_use]
    pub const fn authority_session_id(&self) -> Option<&SessionId> {
        match self {
            Self::Start(_) | Self::List(_) => None,
            Self::Read(request) => Some(&request.session_id),
            Self::Screen(request) => Some(&request.session_id),
            Self::Write(request) => Some(&request.session_id),
            Self::Wait(request) => Some(&request.session_id),
            Self::Inspect(request) => Some(&request.session_id),
            Self::Resize(request) => Some(&request.session_id),
            Self::Signal(request) => Some(&request.session_id),
            Self::Close(request) => Some(&request.session_id),
        }
    }

    /// Says which process is holding the authority this action shows.
    ///
    /// A start and a listing show none, so there is nothing to say it of.
    pub fn attach_process_owner(&mut self, owner: ProcessOwner) {
        let claim = match self {
            Self::Start(_) | Self::List(_) => None,
            Self::Read(request) => request.authority.as_mut(),
            Self::Screen(request) => request.authority.as_mut(),
            Self::Write(request) => request.authority.as_mut(),
            Self::Wait(request) => request.authority.as_mut(),
            Self::Inspect(request) => request.authority.as_mut(),
            Self::Resize(request) => request.authority.as_mut(),
            Self::Signal(request) => request.authority.as_mut(),
            Self::Close(request) => request.authority.as_mut(),
        };
        if let Some(claim) = claim {
            claim.process_owner = Some(owner);
        }
    }

    /// Whether this action has to run in turn with the others on its session.
    ///
    /// Anything that changes a session has to. Nothing a read does outlives it.
    #[must_use]
    pub const fn requires_ordered_mutation(&self) -> bool {
        match self {
            Self::Write(_) | Self::Resize(_) | Self::Signal(_) | Self::Close(_) => true,
            Self::Start(_) | Self::Read(_) | Self::Screen(_) | Self::Inspect(_) | Self::Wait(_) | Self::List(_) => {
                false
            }
        }
    }

    /// What a host must be able to do before this action is worth sending.
    #[must_use]
    pub fn required_capabilities(&self) -> ProtocolCapabilities {
        let mut required = ProtocolCapabilities::AUTHORITY_GENERATIONS;
        match self {
            Self::Start(request) => {
                required = required.with(ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS);
                if request.backend() == Backend::Tmux {
                    required = required.with(ProtocolCapabilities::TMUX_RECOVERY);
                }
            }
            Self::Signal(_) => {
                required = required.with(ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS);
            }
            Self::Close(request) => {
                if request.policy == ClosePolicy::Force {
                    required = required.with(ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS);
                }
            }
            Self::Read(_)
            | Self::Screen(_)
            | Self::Write(_)
            | Self::Wait(_)
            | Self::Inspect(_)
            | Self::List(_)
            | Self::Resize(_) => {}
        }
        required
    }

    /// Whether this action shows the authority it is taken under.
    ///
    /// # Errors
    ///
    /// [`MissingTerminalAuthorityError`] when a start carries no grant, a listing
    /// carries no catalogue authority, or anything else carries no claim.
    pub const fn shows_authority(&self) -> Result<(), MissingTerminalAuthorityError> {
        let shown = match self {
            Self::Start(request) => request.persistence().is_some(),
            Self::List(filters) => filters.owner_authority.is_some(),
            _ => self.claim().is_some(),
        };
        if shown {
            Ok(())
        } else {
            Err(MissingTerminalAuthorityError)
        }
    }
}

/// Where [`TerminalBackend::begin_authorized`] left an action.
///
/// Most actions need nothing more than a registry lock to finish: a
/// read, a write, a close, a resize, a signal, an inspect, a listing, a
/// screen, and a start answered at once by [`crate::request::StartWait::Started`]
/// all produce their [`ActionOutcome`] without ever giving anything up. A
/// wait, or a start with a return condition that is not yet met, cannot
/// finish that way: what is left to do is poll a session for a condition
/// that may take seconds to become true, and holding the registry lock for
/// that long would serialize every other connection behind it. `Pending`
/// carries exactly what that poll needs, and nothing a registry lock
/// guards.
#[derive(Debug, PartialEq, Eq)]
pub enum Step<P> {
    /// The action is already finished.
    Done(ActionOutcome),
    /// The action needs to be polled, unlocked, before it can finish.
    Pending(P),
}

/// Where a lull between polls of a [`Step::Pending`] action landed.
#[derive(Debug)]
pub enum PollStep<T> {
    /// The condition polled for has not been reached yet; poll again after a
    /// lull.
    Continue,
    /// The poll is finished, whichever way it came out.
    Done(T),
}

/// Whatever actually runs terminal actions.
///
/// The one door every action goes through is [`Self::execute`], which no implementor writes:
/// what an implementor writes is what to do once the action has shown its authority.
///
/// Three methods rather than one, so that a caller holding this backend
/// behind a lock, such as `trogonai-harness-terminal`'s own `host.rs`, can drop that lock
/// for however long [`Self::poll_pending`] takes: [`Self::begin_authorized`]
/// runs under the lock and either finishes the action outright or hands back
/// a [`Self::Pending`] that owns everything further polling needs;
/// [`Self::poll_pending`] takes only that `Pending` and a [`CancelToken`], so
/// it can run with the lock released; [`Self::finish_authorized`] takes the
/// lock back up to turn a finished poll into an [`ActionOutcome`]. An
/// implementor with nothing to poll, such as a host that cannot run
/// terminals at all, answers every action from [`Self::begin_authorized`]
/// alone and never has to make [`Self::Pending`] stand for anything.
///
/// `async` rather than sync: `SupportedRegistry`'s real implementation of
/// [`Self::begin_authorized`] needs to `.await` `Session`/`DurableSession`
/// methods (reading output, authorizing a claim, waiting on a child), and
/// nothing implements or calls this trait outside `trogonai-harness-terminal`, so nothing
/// downstream is disturbed by that. `?Send`, the same as every other async
/// trait in this workspace: there is no thread this needs to cross.
#[async_trait(?Send)]
pub trait TerminalBackend {
    /// What running an action can go wrong with.
    type Error: From<MissingTerminalAuthorityError>;

    /// What a [`Step::Pending`] action still needs, once its authority has
    /// been checked and whatever running it to completion does not need the
    /// registry lock for has already run.
    type Pending;

    /// What polling a [`Self::Pending`] action came out to, once it is
    /// finished.
    type Polled;

    /// Runs an action whose authority has already been checked as far as a
    /// registry lock, held once, can take it.
    ///
    /// # Errors
    ///
    /// Whatever running it goes wrong with.
    async fn begin_authorized(
        &mut self,
        request: &ActionRequest,
        cancelled: &CancelToken,
    ) -> Result<Step<Self::Pending>, Self::Error>;

    /// Polls a [`Step::Pending`] action once, without any registry lock held.
    ///
    /// A caller gets [`PollStep::Continue`] back when the condition has not
    /// been reached yet and is expected to wait a while before calling this
    /// again; it owns that wait, not this method, so that nothing here holds
    /// anything across it.
    async fn poll_pending(pending: &mut Self::Pending, cancelled: &CancelToken) -> PollStep<Self::Polled>;

    /// Turns a finished poll into the action's [`ActionOutcome`], under the
    /// registry lock again.
    ///
    /// # Errors
    ///
    /// Whatever the bookkeeping this needs to do to finish goes wrong with.
    async fn finish_authorized(
        &mut self,
        pending: Self::Pending,
        polled: Self::Polled,
    ) -> Result<ActionOutcome, Self::Error>;

    /// Runs an action, once it has shown the authority it is taken under.
    ///
    /// Polls without releasing anything: nothing here holds a lock across
    /// [`Self::poll_pending`] in the first place, so there is nothing for
    /// this all-in-one convenience to drop. A caller that does hold a lock
    /// around this backend, such as `host.rs`, calls the three methods
    /// above directly instead, dropping that lock between
    /// [`Self::begin_authorized`] and [`Self::finish_authorized`].
    ///
    /// # Errors
    ///
    /// [`MissingTerminalAuthorityError`] when the action shows none, and otherwise
    /// whatever running it goes wrong with.
    async fn execute(
        &mut self,
        request: &ActionRequest,
        cancelled: &CancelToken,
    ) -> Result<ActionOutcome, Self::Error> {
        request.shows_authority()?;
        match self.begin_authorized(request, cancelled).await? {
            Step::Done(outcome) => Ok(outcome),
            Step::Pending(mut pending) => loop {
                match Self::poll_pending(&mut pending, cancelled).await {
                    PollStep::Done(polled) => {
                        break self.finish_authorized(pending, polled).await;
                    }
                    PollStep::Continue => {}
                }
            },
        }
    }
}

#[cfg(test)]
mod tests;
