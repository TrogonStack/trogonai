//! Who a terminal session belongs to, and what they may ask of it.
//!
//! A grant is what an owner was given; a claim is what a caller presents to say
//! the grant is theirs. Both name the same principal, and both carry the
//! generation the grant was issued under, so a claim written before the session
//! changed hands cannot be mistaken for one written after.

use serde::{Deserialize, Serialize};

use crate::attention::{ActorRole, AttentionState, WriteLease};
use crate::lifecycle::{Action, Lifecycle};
use crate::limits::MAX_MONITOR_DEFINITIONS;
use crate::monitor::{MonitorLifetime, NotifySchedule};
use crate::shell::{Backend, PollSchedule};
use crate::text::{AbsolutePath, AuthorityText, CommandText};
use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::process_token::TokenMatch;

/// How the person on the other end is talking to trogonai.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportRole {
    /// A person at a terminal.
    Interactive,
    /// A run with nobody watching.
    Headless,
    /// An editor speaking the agent client protocol.
    Acp,
}

impl TransportRole {
    /// The name this role is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Headless => "headless",
            Self::Acp => "acp",
        }
    }
}

/// How long a terminal outlives the thing that asked for it.
///
/// There is one answer today, and it is written down as an enum because the
/// reference writes it down as one: a terminal belongs to the session that
/// opened it and goes away with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalLifetime {
    /// It lives as long as the session that opened it.
    #[default]
    Session,
}

/// Who a terminal session belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Principal {
    /// The profile the session is running under.
    pub profile_user: AuthorityText,
    /// The session that opened the terminal.
    pub durable_session_id: SessionId,
    /// The workspace the session is working in.
    pub workspace_root: AuthorityText,
    /// Where the terminal was opened.
    pub cwd: AuthorityText,
    /// How the person is talking to trogonai.
    pub transport_role: TransportRole,
    /// What runs the terminal.
    pub backend: Backend,
    /// How long it lives.
    pub lifetime: TerminalLifetime,
}

/// Who a terminal session belongs to, as the owner catalog records it.
///
/// The catalog is read by other processes looking for terminals they might
/// take over, so it records less than a [`Principal`] does: no working
/// directory and no backend, because neither says whose the session is. The
/// workspace root it does record has to name one place from anywhere, which is
/// why it is an [`AbsolutePath`] here and plain text on [`Principal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerCatalogPrincipal {
    /// The profile the session is running under.
    pub profile_user: AuthorityText,
    /// The session that opened the terminal.
    pub durable_session_id: SessionId,
    /// The workspace the session is working in.
    pub workspace_root: AbsolutePath,
    /// How the person is talking to trogonai.
    pub transport_role: TransportRole,
}

/// A proof that is all zeroes, which is what an unset one looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a proof of nothing is not a proof")]
pub struct EmptyProofError;

/// The name [`EmptyProofError`] had before every error type ended in `Error`.
pub type EmptyProof = EmptyProofError;

/// What a caller shows to say a grant is theirs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "ProofWire", into = "ProofWire")]
pub struct HolderProof([u8; 32]);

impl HolderProof {
    /// A proof, if these bytes are one.
    ///
    /// # Errors
    ///
    /// [`EmptyProofError`] when every byte is zero, which is what an uninitialised
    /// proof looks like and never what a real one does.
    pub fn new(bytes: [u8; 32]) -> Result<Self, EmptyProofError> {
        if bytes.iter().all(|byte| *byte == 0) {
            Err(EmptyProofError)
        } else {
            Ok(Self(bytes))
        }
    }

    /// The proof itself.
    #[must_use]
    pub const fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// What a caller shows the owner catalog to say a recorded terminal is theirs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "ProofWire", into = "ProofWire")]
pub struct OwnerCatalogProof([u8; 32]);

impl OwnerCatalogProof {
    /// A proof, if these bytes are one.
    ///
    /// # Errors
    ///
    /// [`EmptyProofError`] when every byte is zero.
    pub fn new(bytes: [u8; 32]) -> Result<Self, EmptyProofError> {
        if bytes.iter().all(|byte| *byte == 0) {
            Err(EmptyProofError)
        } else {
            Ok(Self(bytes))
        }
    }

    /// The proof itself.
    #[must_use]
    pub const fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// A claim against a terminal the owner catalog recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerCatalogAuthorityClaim {
    /// Whose the terminal is.
    pub principal: OwnerCatalogPrincipal,
    /// Which side of the session is claiming it.
    pub actor: ActorRole,
    /// What says the claim is theirs.
    pub proof: OwnerCatalogProof,
}

/// What may be asked of a terminal session.
///
/// Here it is one word with a named bit for each action, so two sets of controls intersect with
/// an `and` and the whole set is one comparison rather than ten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(from = "AllowedControlsWire", into = "AllowedControlsWire")]
pub struct AllowedControls(u16);

impl AllowedControls {
    /// Reading what the session has written.
    pub const READ: Self = Self(1 << 0);
    /// Reading the screen the session is showing.
    pub const SCREEN: Self = Self(1 << 1);
    /// Writing to the session.
    pub const WRITE: Self = Self(1 << 2);
    /// Waiting for the session to reach a condition.
    pub const WAIT: Self = Self(1 << 3);
    /// Changing what watches the session.
    pub const MONITOR: Self = Self(1 << 4);
    /// Reading what the session is.
    pub const INSPECT: Self = Self(1 << 5);
    /// Naming the sessions there are.
    pub const LIST: Self = Self(1 << 6);
    /// Changing the session's size.
    pub const RESIZE: Self = Self(1 << 7);
    /// Signalling the session.
    pub const SIGNAL: Self = Self(1 << 8);
    /// Closing the session.
    pub const CLOSE: Self = Self(1 << 9);

    /// Nothing.
    pub const NONE: Self = Self(0);

    /// Everything an action may ask. The monitor bit is separate: it only
    /// admits legacy repeated-probe grants, not a live Monitor action.
    #[must_use]
    pub const fn full() -> Self {
        Self(
            Self::READ.0
                | Self::SCREEN.0
                | Self::WRITE.0
                | Self::WAIT.0
                | Self::INSPECT.0
                | Self::LIST.0
                | Self::RESIZE.0
                | Self::SIGNAL.0
                | Self::CLOSE.0,
        )
    }

    /// Whether the monitor control bit is set.
    ///
    /// Kept for legacy repeated-probe grants after the Monitor action left
    /// the surface; [`Self::allows`] has no Monitor arm to ask.
    #[must_use]
    pub const fn allows_monitor(self) -> bool {
        self.0 & Self::MONITOR.0 != 0
    }

    /// What a person who has taken a session over may ask.
    ///
    /// A takeover is somebody typing. They see the screen, they type, and they
    /// change the window they are typing into. Everything else stays with
    /// whoever was driving the session before they took it.
    #[must_use]
    pub const fn human_takeover() -> Self {
        Self(Self::SCREEN.0 | Self::WRITE.0 | Self::RESIZE.0)
    }

    /// What a session in this state can be asked at all.
    #[must_use]
    pub const fn during(lifecycle: Lifecycle) -> Self {
        match lifecycle {
            Lifecycle::Starting | Lifecycle::Running => Self(
                Self::READ.0
                    | Self::SCREEN.0
                    | Self::WRITE.0
                    | Self::WAIT.0
                    | Self::INSPECT.0
                    | Self::LIST.0
                    | Self::RESIZE.0
                    | Self::SIGNAL.0
                    | Self::CLOSE.0,
            ),
            Lifecycle::Exited | Lifecycle::Lost => {
                Self(Self::READ.0 | Self::SCREEN.0 | Self::WAIT.0 | Self::INSPECT.0 | Self::LIST.0 | Self::CLOSE.0)
            }
            Lifecycle::Closed => Self(Self::READ.0 | Self::SCREEN.0 | Self::INSPECT.0 | Self::LIST.0),
        }
    }

    /// Whether anything at all may be asked.
    #[must_use]
    pub const fn any(self) -> bool {
        self.0 != 0
    }

    /// Whether this action may be asked.
    ///
    /// Starting is never among them: a session that exists was already started,
    /// and one that does not has nobody to grant anything.
    #[must_use]
    pub const fn allows(self, action: Action) -> bool {
        let control = match action {
            Action::Start => return false,
            Action::Read => Self::READ,
            Action::Screen => Self::SCREEN,
            Action::Write => Self::WRITE,
            Action::Wait => Self::WAIT,
            Action::Inspect => Self::INSPECT,
            Action::List => Self::LIST,
            Action::Resize => Self::RESIZE,
            Action::Signal => Self::SIGNAL,
            Action::Close => Self::CLOSE,
        };
        self.0 & control.0 != 0
    }

    /// What both of these allow.
    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// These, and that as well.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// These, less that.
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// What this actor may ask of a session in this state right now.
    ///
    /// A grant says what someone was given; the session's state says what is
    /// possible at all; the write lease says who is typing. Where a lease is
    /// held by the other side, writing is off the list until it is given back,
    /// however broad the grant was.
    #[must_use]
    pub fn projected(self, lifecycle: Lifecycle, actor: ActorRole, attention: AttentionState) -> Self {
        let projected = Self::during(lifecycle).intersect(self);
        let held_by = match actor {
            ActorRole::Human => WriteLease::Human,
            ActorRole::Agent => WriteLease::Agent,
        };
        let lease = attention.write_lease();
        if lease != WriteLease::None && lease != held_by {
            projected.without(Self::WRITE)
        } else {
            projected
        }
    }
}

/// A generation past the last one there can be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("there is no generation after this one")]
pub struct AuthorityGenerationExhaustedError;

/// The name [`AuthorityGenerationExhaustedError`] had before every error type ended in `Error`.
pub type AuthorityGenerationExhausted = AuthorityGenerationExhaustedError;

/// Which hand-over of a terminal a grant belongs to.
///
/// Sessions change hands, and every hand-over advances the generation before
/// anything is claimed under it. A claim carrying an older generation is one
/// written before the hand-over, which is exactly what it is here to catch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AuthorityGeneration {
    value: std::num::NonZeroU64,
}

impl AuthorityGeneration {
    /// The first generation.
    #[must_use]
    pub const fn first() -> Self {
        Self {
            value: std::num::NonZeroU64::MIN,
        }
    }

    /// A generation.
    #[must_use]
    pub const fn new(value: std::num::NonZeroU64) -> Self {
        Self { value }
    }

    /// Which one it is.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.value.get()
    }

    /// The generation after this one.
    ///
    /// # Errors
    ///
    /// [`AuthorityGenerationExhaustedError`] when there is no next one to hand out.
    pub fn next(self) -> Result<Self, AuthorityGenerationExhaustedError> {
        self.value
            .checked_add(1)
            .map(|value| Self { value })
            .ok_or(AuthorityGenerationExhaustedError)
    }
}

/// A probe a grant allows to be run over and over on a schedule.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepeatedProbeAuthority {
    /// What may be run.
    pub command: CommandText,
    /// Where it may be run.
    pub cwd: AbsolutePath,
    /// How often it may be run.
    pub check_schedule: PollSchedule,
    /// When its answer may be reported.
    pub notify_schedule: NotifySchedule,
    /// How long it may go on.
    pub lifetime: MonitorLifetime,
}

/// A grant that allows nothing, or allows probes it cannot run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InvalidAuthorityGrantError {
    /// The grant allows nothing at all, which is not a grant.
    #[error("a grant that allows nothing is not a grant")]
    NoControls,
    /// More repeated probes than a session may hold.
    #[error("a grant may allow at most {MAX_MONITOR_DEFINITIONS} repeated probes")]
    TooManyProbes,
    /// Repeated probes without the right to run monitors at all.
    #[error("a grant that allows repeated probes has to allow monitors")]
    ProbesWithoutMonitor,
}

/// The name [`InvalidAuthorityGrantError`] had before every error type ended in `Error`.
pub type InvalidAuthorityGrant = InvalidAuthorityGrantError;

/// What the owner of a terminal session was given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "AuthorityGrantWire", into = "AuthorityGrantWire")]
pub struct AuthorityGrant {
    principal: Principal,
    actor: ActorRole,
    controls: AllowedControls,
    generation: AuthorityGeneration,
    repeated_probes: Vec<RepeatedProbeAuthority>,
}

impl AuthorityGrant {
    /// A grant, if it grants something that hangs together.
    ///
    /// # Errors
    ///
    /// [`InvalidAuthorityGrantError`] when the grant allows nothing, carries more
    /// repeated probes than a session may hold, or carries probes without the
    /// right to run monitors at all.
    pub fn new(
        principal: Principal,
        actor: ActorRole,
        controls: AllowedControls,
        generation: AuthorityGeneration,
        repeated_probes: Vec<RepeatedProbeAuthority>,
    ) -> Result<Self, InvalidAuthorityGrantError> {
        if !controls.any() {
            return Err(InvalidAuthorityGrantError::NoControls);
        }
        if repeated_probes.len() > MAX_MONITOR_DEFINITIONS {
            return Err(InvalidAuthorityGrantError::TooManyProbes);
        }
        if !repeated_probes.is_empty() && !controls.allows_monitor() {
            return Err(InvalidAuthorityGrantError::ProbesWithoutMonitor);
        }
        Ok(Self {
            principal,
            actor,
            controls,
            generation,
            repeated_probes,
        })
    }

    /// Whose the session is.
    #[must_use]
    pub const fn principal(&self) -> &Principal {
        &self.principal
    }

    /// Which side of the session holds it.
    #[must_use]
    pub const fn actor(&self) -> ActorRole {
        self.actor
    }

    /// What it allows.
    #[must_use]
    pub const fn controls(&self) -> AllowedControls {
        self.controls
    }

    /// Which hand-over it belongs to.
    #[must_use]
    pub const fn generation(&self) -> AuthorityGeneration {
        self.generation
    }

    /// The probes it allows to be run over and over.
    #[must_use]
    pub fn repeated_probes(&self) -> &[RepeatedProbeAuthority] {
        &self.repeated_probes
    }
}

/// A process owner that names no process, or shows no token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum InvalidProcessOwnerError {
    /// A process id no process has.
    #[error("that is not a process id")]
    Pid,
    /// A token that is empty or longer than one may be.
    #[error("a process token is between 1 and {} bytes", ProcessOwner::MAX_TOKEN_BYTES)]
    Token,
}

/// The name [`InvalidProcessOwnerError`] had before every error type ended in `Error`.
pub type InvalidProcessOwner = InvalidProcessOwnerError;

/// The process holding a claim, for claims that outlive a single request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProcessOwner {
    pid: i32,
    process_token: String,
}

impl ProcessOwner {
    /// The longest a process token may be.
    pub const MAX_TOKEN_BYTES: usize = 128;

    /// A process owner, if it names a process and shows a token.
    ///
    /// # Errors
    ///
    /// [`InvalidProcessOwnerError`] when the process id is not one a process could
    /// have, or the token is empty or too long.
    pub fn new(pid: i32, process_token: impl Into<String>) -> Result<Self, InvalidProcessOwnerError> {
        if pid <= 0 {
            return Err(InvalidProcessOwnerError::Pid);
        }
        let process_token = process_token.into();
        if process_token.is_empty() || process_token.len() > Self::MAX_TOKEN_BYTES {
            return Err(InvalidProcessOwnerError::Token);
        }
        Ok(Self { pid, process_token })
    }

    /// Which process.
    #[must_use]
    pub const fn pid(&self) -> i32 {
        self.pid
    }

    /// What it shows.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.process_token
    }

    /// Whether this process is still the run that showed the token.
    ///
    /// A token that no longer parses names no run at all.
    #[must_use]
    pub fn presence(&self, processes: &dyn BackgroundProcesses) -> TokenMatch {
        let Ok(token) = self.process_token.parse() else {
            return TokenMatch::Mismatched;
        };
        processes.match_token(&self.pid.to_string(), &token)
    }
}

/// What a caller presents to say a grant is theirs.
///
/// The process owner is not written out when a claim is stringified. It says
/// which process is holding the claim, which is the local side of the
/// conversation and means nothing to the host reading it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityClaim {
    /// Whose the session is.
    pub principal: Principal,
    /// Which side of the session is claiming it.
    pub actor: ActorRole,
    /// Which hand-over the claim was written under.
    pub generation: AuthorityGeneration,
    /// What says the claim is theirs.
    pub proof: HolderProof,
    /// The process holding it, when one is holding it.
    #[serde(skip)]
    pub process_owner: Option<ProcessOwner>,
}

/// A proof as it is written down, which is thirty two bytes and no promise.
#[derive(Serialize, Deserialize)]
struct ProofWire {
    bytes: [u8; 32],
}

impl TryFrom<ProofWire> for HolderProof {
    type Error = EmptyProofError;

    fn try_from(wire: ProofWire) -> Result<Self, Self::Error> {
        Self::new(wire.bytes)
    }
}

impl From<HolderProof> for ProofWire {
    fn from(proof: HolderProof) -> Self {
        Self { bytes: *proof.bytes() }
    }
}

impl TryFrom<ProofWire> for OwnerCatalogProof {
    type Error = EmptyProofError;

    fn try_from(wire: ProofWire) -> Result<Self, Self::Error> {
        Self::new(wire.bytes)
    }
}

impl From<OwnerCatalogProof> for ProofWire {
    fn from(proof: OwnerCatalogProof) -> Self {
        Self { bytes: *proof.bytes() }
    }
}

#[derive(Serialize, Deserialize)]
struct AllowedControlsWire {
    read: bool,
    screen: bool,
    write: bool,
    wait: bool,
    monitor: bool,
    inspect: bool,
    list: bool,
    resize: bool,
    signal: bool,
    close: bool,
}

impl From<AllowedControlsWire> for AllowedControls {
    fn from(wire: AllowedControlsWire) -> Self {
        let mut controls = Self::NONE;
        for (allowed, control) in [
            (wire.read, Self::READ),
            (wire.screen, Self::SCREEN),
            (wire.write, Self::WRITE),
            (wire.wait, Self::WAIT),
            (wire.monitor, Self::MONITOR),
            (wire.inspect, Self::INSPECT),
            (wire.list, Self::LIST),
            (wire.resize, Self::RESIZE),
            (wire.signal, Self::SIGNAL),
            (wire.close, Self::CLOSE),
        ] {
            if allowed {
                controls = controls.with(control);
            }
        }
        controls
    }
}

impl From<AllowedControls> for AllowedControlsWire {
    fn from(controls: AllowedControls) -> Self {
        let holds = |control: AllowedControls| controls.intersect(control).any();
        Self {
            read: holds(AllowedControls::READ),
            screen: holds(AllowedControls::SCREEN),
            write: holds(AllowedControls::WRITE),
            wait: holds(AllowedControls::WAIT),
            monitor: holds(AllowedControls::MONITOR),
            inspect: holds(AllowedControls::INSPECT),
            list: holds(AllowedControls::LIST),
            resize: holds(AllowedControls::RESIZE),
            signal: holds(AllowedControls::SIGNAL),
            close: holds(AllowedControls::CLOSE),
        }
    }
}

/// A grant as it is written down, which is four parts and a list, and no
/// promise that they hang together.
#[derive(Serialize, Deserialize)]
struct AuthorityGrantWire {
    principal: Principal,
    actor: ActorRole,
    controls: AllowedControls,
    generation: AuthorityGeneration,
    repeated_probes: Vec<RepeatedProbeAuthority>,
}

impl TryFrom<AuthorityGrantWire> for AuthorityGrant {
    type Error = InvalidAuthorityGrantError;

    fn try_from(wire: AuthorityGrantWire) -> Result<Self, Self::Error> {
        Self::new(
            wire.principal,
            wire.actor,
            wire.controls,
            wire.generation,
            wire.repeated_probes,
        )
    }
}

impl From<AuthorityGrant> for AuthorityGrantWire {
    fn from(grant: AuthorityGrant) -> Self {
        Self {
            principal: grant.principal,
            actor: grant.actor,
            controls: grant.controls,
            generation: grant.generation,
            repeated_probes: grant.repeated_probes,
        }
    }
}

#[cfg(test)]
mod tests;
