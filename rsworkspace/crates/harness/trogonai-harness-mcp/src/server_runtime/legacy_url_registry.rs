//! What the runtime remembers about legacy URL interactions that are still open.
//!
//! The `2025-11-25` legacy wire says a URL interaction finished by sending a
//! notification, and the notification can arrive before anybody is waiting for
//! it, twice, or long after the connection it belongs to is gone. So what was
//! asked is written down when it is asked, an answer that turns up early is
//! held until somebody comes for it, and both are thrown away as soon as the
//! connection they belong to is not the current one any more.
//!
//! Three things are kept here. A *candidate* is an elicitation the runtime issued and
//! has not finished with. A *window* is a stretch of one connection during
//! which an early answer is worth holding at all. An *early completion* is an
//! answer that arrived inside a window with no candidate yet to attach it to.

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;

use crate::call_result::InputOrigin;
use crate::call_result::LegacyUrlCompletionStatus;
use crate::elicitation::LegacyUrlCompletionIdentity;
use crate::legacy_url_completion::{
    Candidate, CandidateStatus, EarlyCompletion, Waiter, Window, WireCompletionIdentity,
};
use crate::server_runtime::catalog::ServerState;
use crate::server_runtime::limits::{
    EARLY_LEGACY_URL_COMPLETION_TTL_MS, MAX_EARLY_LEGACY_URL_COMPLETIONS_PER_WINDOW,
    MAX_LEGACY_URL_COMPLETION_CANDIDATES, MAX_LEGACY_URL_COMPLETION_WINDOWS, MAX_PENDING_LEGACY_URL_WAITERS,
};
use crate::server_runtime::server::McpServer;
use crate::tool_subscription::NotificationSource;

mod constants;
use constants::TRACE_SCOPE;

/// Whether the connection a legacy URL notification belongs to is still the
/// one the server has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SourceState {
    /// The connection is live and the credentials behind it still stand.
    Current,
    /// The connection is live, but credentials are being given up, so nothing
    /// asked under them may be answered until it has been readmitted.
    LogoutFenced,
    /// Whatever this is about is gone.
    #[default]
    Stale,
}

impl SourceState {
    /// Whether the source is current, and nothing else.
    #[must_use]
    pub const fn current(self) -> bool {
        matches!(self, Self::Current)
    }
}

/// What the runtime as a whole is doing while a source is being judged.
///
/// They are arguments here so the judgement can be made about a runtime that is not holding the
/// registry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RuntimeStatus {
    /// Whether servers are being discovered right now, which moves generations
    /// out from under anything in flight.
    pub discovering: bool,
    /// Whether the runtime is being retired.
    pub retiring: bool,
    /// The runtime generation legacy URL work is being done under.
    pub legacy_url_generation: u64,
}

/// Where a legacy URL notification claims to have come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceIdentity<'source> {
    /// The connection it arrived on.
    pub source: NotificationSource<'source>,
    /// The runtime that owned that connection.
    pub runtime_generation: u64,
}

/// Everything needed to judge one source, gathered.
///
/// The three travel together everywhere: what the runtime is doing, the server
/// the claim is about, and the claim itself. They are one value so that no
/// caller can judge a claim against a different server than the one it names.
#[derive(Clone, Copy, Debug)]
pub struct SourceCheck<'call> {
    /// What the runtime is doing.
    pub status: RuntimeStatus,
    /// The server the claim names, when the runtime still has one.
    pub server: Option<&'call McpServer>,
    /// The claim.
    pub identity: SourceIdentity<'call>,
}

mod source_authority_sealed;

/// A source judgement obtained from the live server or its guarded witness.
pub trait SourceAuthority: source_authority_sealed::Sealed {
    /// The notification identity being judged.
    fn identity(&self) -> SourceIdentity<'_>;
    /// Whether that identity still belongs to the guarded connection.
    fn state(&self) -> SourceState;
}

impl source_authority_sealed::Sealed for SourceCheck<'_> {}
impl SourceAuthority for SourceCheck<'_> {
    fn identity(&self) -> SourceIdentity<'_> {
        self.identity
    }
    fn state(&self) -> SourceState {
        source_state(self)
    }
}

/// An owned identity captured while the actual server is exclusively held.
///
/// Callbacks cannot reborrow a server whose transport owns their current call.
#[derive(Clone, Debug)]
pub struct SourceWitness {
    server_name: String,
    state: ServerState,
    connection_generation: u64,
    client_generation: u64,
    catalog_generation: u64,
    auth_generation: u64,
    logout_fenced: bool,
}

impl SourceWitness {
    /// Captures the actual server, including its dispatcher's generation.
    #[must_use]
    pub fn of(server: &McpServer) -> Self {
        Self::for_call(
            server,
            server
                .connection
                .transport
                .stdio()
                .map_or(server.connection_generation, |dispatcher| {
                    dispatcher.connection_generation()
                }),
        )
    }

    /// Captures a call whose actual dispatcher is temporarily outside the server.
    #[must_use]
    pub fn for_call(server: &McpServer, client_generation: u64) -> Self {
        Self {
            server_name: server.config.name.clone(),
            state: server.state,
            connection_generation: server.connection_generation,
            client_generation,
            catalog_generation: server.catalog_generation,
            auth_generation: server.auth_generation,
            logout_fenced: server.auth_logout_in_progress,
        }
    }

    /// The catalog this witness was taken under.
    #[must_use]
    pub const fn catalog_generation(&self) -> u64 {
        self.catalog_generation
    }
}

/// A witnessed connection checked against the runtime's current status.
#[derive(Clone, Copy, Debug)]
pub struct WitnessCheck<'call> {
    /// The runtime status revalidated by the owner before this judgement.
    pub status: RuntimeStatus,
    /// The witness captured from the actual exclusively held server.
    pub witness: Option<&'call SourceWitness>,
    /// The identity the notification or callback claims.
    pub identity: SourceIdentity<'call>,
}

impl source_authority_sealed::Sealed for WitnessCheck<'_> {}
impl SourceAuthority for WitnessCheck<'_> {
    fn identity(&self) -> SourceIdentity<'_> {
        self.identity
    }
    fn state(&self) -> SourceState {
        let Some(witness) = self.witness else {
            return SourceState::Stale;
        };
        let identity = self.identity;
        if self.status.discovering
            || self.status.retiring
            || self.status.legacy_url_generation != identity.runtime_generation
            || witness.state != ServerState::Ready
            || witness.server_name != identity.source.server_name
            || witness.connection_generation != identity.source.connection_generation
            || witness.client_generation != identity.source.client_generation
            || witness.auth_generation != identity.source.auth_generation
        {
            return SourceState::Stale;
        }
        if witness.logout_fenced {
            SourceState::LogoutFenced
        } else {
            SourceState::Current
        }
    }
}

/// Whether a notification claiming this source is still about anything.
///
/// Every generation has to agree, not just the server name: a name repeats
/// across reconnects, and answering a question that was asked on a connection
/// that has since been replaced would close the wrong one.
#[must_use]
pub fn source_state(check: &SourceCheck<'_>) -> SourceState {
    let identity = &check.identity;
    if check.status.discovering
        || check.status.retiring
        || check.status.legacy_url_generation != identity.runtime_generation
    {
        return SourceState::Stale;
    }
    let Some(server) = check.server else {
        return SourceState::Stale;
    };
    if server.state != ServerState::Ready
        || server.connection_generation != identity.source.connection_generation
        || server.auth_generation != identity.source.auth_generation
    {
        return SourceState::Stale;
    }
    let client_generation = server
        .connection
        .transport
        .stdio()
        .map_or(server.connection_generation, |dispatcher| {
            dispatcher.connection_generation()
        });
    if client_generation != identity.source.client_generation {
        return SourceState::Stale;
    }
    if server.auth_logout_in_progress {
        SourceState::LogoutFenced
    } else {
        SourceState::Current
    }
}

/// Why a window could not be opened or candidates could not be written down.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum RegisterError {
    /// The connection this is about is not the current one any more.
    #[error("the connection the interaction belongs to is gone")]
    Cancelled,
    /// There is no room left for another one.
    #[error("too many legacy URL interactions are already open")]
    LimitExceeded,
    /// Every window generation has been handed out.
    #[error("no window generations are left")]
    GenerationExhausted,
    /// The same elicitation identifier was offered twice.
    #[error("the same elicitation identifier was issued twice")]
    DuplicateElicitationId,
}

/// One stretch of one connection during which an early answer is held.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WindowEntry {
    server_name: String,
    connection_generation: u64,
    client_generation: u64,
    auth_generation: u64,
    runtime_generation: u64,
    generation: u64,
}

impl WindowEntry {
    fn view(&self) -> Window<'_> {
        Window {
            source: NotificationSource {
                server_name: &self.server_name,
                connection_generation: self.connection_generation,
                client_generation: self.client_generation,
                auth_generation: self.auth_generation,
            },
            runtime_generation: self.runtime_generation,
            generation: self.generation,
        }
    }

    fn matches_wire(&self, completion: &WireCompletionIdentity<'_>) -> bool {
        self.runtime_generation == completion.runtime_generation
            && self.connection_generation == completion.connection_generation
            && self.client_generation == completion.client_generation
            && self.auth_generation == completion.auth_generation
            && self.server_name == completion.server_name
    }

    fn matches(&self, identity: &SourceIdentity<'_>) -> bool {
        self.runtime_generation == identity.runtime_generation
            && self.connection_generation == identity.source.connection_generation
            && self.client_generation == identity.source.client_generation
            && self.auth_generation == identity.source.auth_generation
            && self.server_name == identity.source.server_name
    }
}

/// Everything the runtime is holding about legacy URL interactions.
#[derive(Debug)]
pub struct LegacyUrlRegistry {
    candidates: Vec<Candidate>,
    windows: Vec<WindowEntry>,
    early: Vec<EarlyCompletion>,
    next_window_generation: u64,
}

impl Default for LegacyUrlRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LegacyUrlRegistry {
    /// A registry holding nothing.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            candidates: Vec::new(),
            windows: Vec::new(),
            early: Vec::new(),
            next_window_generation: 1,
        }
    }

    /// The elicitations the runtime has issued and not finished with.
    #[must_use]
    pub fn candidates(&self) -> &[Candidate] {
        &self.candidates
    }

    /// The stretches of connection an early answer is still held for.
    pub fn windows(&self) -> impl Iterator<Item = Window<'_>> {
        self.windows.iter().map(WindowEntry::view)
    }

    /// The answers that arrived before anybody was waiting for them.
    #[must_use]
    pub fn early_completions(&self) -> &[EarlyCompletion] {
        &self.early
    }

    /// Opens a stretch during which answers on this connection are held.
    ///
    /// A window is only opened against a source that is current: an answer held
    /// for a connection that has already gone is an answer nobody will come
    /// for.
    pub fn begin_window(&mut self, check: &impl SourceAuthority) -> Result<u64, RegisterError> {
        if !check.state().current() {
            return Err(RegisterError::Cancelled);
        }
        let identity = &check.identity();
        if self.windows.len() >= MAX_LEGACY_URL_COMPLETION_WINDOWS {
            return Err(RegisterError::LimitExceeded);
        }
        let generation = self.next_window_generation;
        self.next_window_generation = generation.checked_add(1).ok_or(RegisterError::GenerationExhausted)?;
        self.windows.push(WindowEntry {
            server_name: identity.source.server_name.to_owned(),
            connection_generation: identity.source.connection_generation,
            client_generation: identity.source.client_generation,
            auth_generation: identity.source.auth_generation,
            runtime_generation: identity.runtime_generation,
            generation,
        });
        Ok(generation)
    }

    /// Closes a window, and throws away whatever it was holding.
    ///
    /// Anything still held when the window closes is an answer no candidate
    /// ever claimed, which means it was about something the runtime never asked.
    ///
    /// Here whether it was is reported, because a caller that closed the same window twice
    /// should be able to see that it did.
    pub fn end_window(&mut self, identity: &SourceIdentity<'_>, window_generation: u64, tracer: &Tracer) -> bool {
        let Some(index) = self
            .windows
            .iter()
            .position(|window| window.generation == window_generation && window.matches(identity))
        else {
            return false;
        };
        self.windows.swap_remove(index);
        self.drop_unverified(window_generation, tracer);
        true
    }

    /// Throws away everything held for a connection that is not there any more.
    ///
    /// An answer held against a connection that has gone is an answer nobody
    /// will come for, and a candidate on it is an elicitation nobody can still
    /// close.
    pub fn drop_for_source(&mut self, server_name: &str, connection_generation: u64, tracer: &Tracer) {
        self.early.retain(|pending| {
            if pending.server_name != server_name || pending.connection_generation != connection_generation {
                return true;
            }
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "dropped early legacy URL completion server={} elicitation_id={} reason=source_invalidated",
                pending.server_name,
                pending.elicitation_id
            );
            false
        });
        self.candidates.retain(|candidate| {
            if candidate.server_name != server_name || candidate.connection_generation != connection_generation {
                return true;
            }
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "dropped legacy URL completion candidate server={} elicitation_id={} reason=source_invalidated",
                candidate.server_name,
                candidate.elicitation_id
            );
            false
        });
    }

    /// Throws away every answer and every candidate, because the runtime that
    /// asked is retiring.
    pub fn drop_everything(&mut self, tracer: &Tracer) {
        for pending in &self.early {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "dropped early legacy URL completion server={} elicitation_id={} reason=runtime_retired",
                pending.server_name,
                pending.elicitation_id
            );
        }
        self.early.clear();
        for candidate in &self.candidates {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "dropped legacy URL completion candidate server={} elicitation_id={} reason=runtime_retired",
                candidate.server_name,
                candidate.elicitation_id
            );
        }
        self.candidates.clear();
    }

    fn drop_unverified(&mut self, window_generation: u64, tracer: &Tracer) {
        self.early.retain(|pending| {
            if pending.window_generation != window_generation {
                return true;
            }
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "ignored unmatched legacy URL completion server={} elicitation_id={} reason=no_candidate",
                pending.server_name,
                pending.elicitation_id
            );
            false
        });
    }

    /// Throws away held answers nobody came for in time.
    ///
    /// It is handed in so the whole of one notification is judged against one reading.
    pub fn prune_early(&mut self, now_ms: i64, tracer: &Tracer) {
        self.early.retain(|pending| {
            if pending.deadline_ms >= now_ms {
                return true;
            }
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "dropped early legacy URL completion server={} elicitation_id={} reason=expired",
                pending.server_name,
                pending.elicitation_id
            );
            false
        });
    }

    /// Writes down an answer that arrived with no candidate to attach it to.
    ///
    /// An answer about an elicitation the runtime is holding only moves that candidate
    /// along. An answer about one the runtime has not written down yet is held against
    /// every open window it could belong to, and an answer that fits no window
    /// at all is about a connection the runtime is not on any more.
    pub fn journal_early(
        &mut self,
        completion: &WireCompletionIdentity<'_>,
        logout_fenced: bool,
        now_ms: i64,
        tracer: &Tracer,
    ) {
        if let Some(candidate) = self
            .candidates
            .iter_mut()
            .find(|candidate| candidate.matches_wire(completion))
        {
            if candidate.status == CandidateStatus::Issued {
                candidate.status = if logout_fenced {
                    CandidateStatus::LogoutFenced
                } else {
                    CandidateStatus::Early
                };
            }
            return;
        }

        self.prune_early(now_ms, tracer);
        let deadline_ms = now_ms.saturating_add(EARLY_LEGACY_URL_COMPLETION_TTL_MS);
        let generations: Vec<u64> = self
            .windows
            .iter()
            .filter(|window| window.matches_wire(completion))
            .map(|window| window.generation)
            .collect();
        if generations.is_empty() {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "ignored unknown legacy URL completion server={} elicitation_id={}",
                completion.server_name,
                completion.elicitation_id
            );
            return;
        }
        for window_generation in generations {
            self.hold_for_window(completion, logout_fenced, window_generation, deadline_ms, tracer);
        }
    }

    fn hold_for_window(
        &mut self,
        completion: &WireCompletionIdentity<'_>,
        logout_fenced: bool,
        window_generation: u64,
        deadline_ms: i64,
        tracer: &Tracer,
    ) {
        let mut held = 0usize;
        let mut eviction_index = None;
        for (index, pending) in self.early.iter().enumerate() {
            if pending.window_generation != window_generation {
                continue;
            }
            held += 1;
            if eviction_index.is_none() {
                eviction_index = Some(index);
            }
            if pending.runtime_generation == completion.runtime_generation
                && pending.connection_generation == completion.connection_generation
                && pending.client_generation == completion.client_generation
                && pending.auth_generation == completion.auth_generation
                && pending.server_name == completion.server_name
                && pending.elicitation_id == completion.elicitation_id
            {
                return;
            }
        }
        if held >= MAX_EARLY_LEGACY_URL_COMPLETIONS_PER_WINDOW
            && let Some(index) = eviction_index
        {
            let evicted = self.early.swap_remove(index);
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "dropped early legacy URL completion server={} elicitation_id={} reason=capacity",
                evicted.server_name,
                evicted.elicitation_id
            );
        }
        self.early.push(EarlyCompletion {
            server_name: completion.server_name.to_owned(),
            elicitation_id: completion.elicitation_id.to_owned(),
            runtime_generation: completion.runtime_generation,
            connection_generation: completion.connection_generation,
            client_generation: completion.client_generation,
            auth_generation: completion.auth_generation,
            window_generation,
            deadline_ms,
            logout_fenced,
        });
    }

    /// Writes down elicitations the runtime is about to issue.
    ///
    /// Nothing is written down until every identifier has been checked, so a
    /// batch with a repeat in it leaves the registry as it was rather than
    /// half-written and then unwound.
    ///
    /// Anything already held for this window that one of these turns out to be
    /// about is attached to it here and stops being held separately.
    pub fn register_candidates(
        &mut self,
        check: &impl SourceAuthority,
        window_generation: Option<u64>,
        ids: &[&str],
        now_ms: i64,
        tracer: &Tracer,
    ) -> Result<(), RegisterError> {
        let identity = &check.identity();
        match check.state() {
            SourceState::Stale => return Err(RegisterError::Cancelled),
            SourceState::LogoutFenced if window_generation.is_none() => {
                return Err(RegisterError::Cancelled);
            }
            SourceState::LogoutFenced | SourceState::Current => {}
        }
        if let Some(generation) = window_generation
            && !self
                .windows
                .iter()
                .any(|window| window.generation == generation && window.matches(identity))
        {
            return Err(RegisterError::Cancelled);
        }
        for (index, id) in ids.iter().enumerate() {
            if ids[..index].contains(id) {
                return Err(RegisterError::DuplicateElicitationId);
            }
            if self.candidates.iter().any(|candidate| {
                candidate.matches_wire(&WireCompletionIdentity {
                    server_name: identity.source.server_name,
                    elicitation_id: id,
                    runtime_generation: identity.runtime_generation,
                    connection_generation: identity.source.connection_generation,
                    client_generation: identity.source.client_generation,
                    auth_generation: identity.source.auth_generation,
                })
            }) {
                return Err(RegisterError::DuplicateElicitationId);
            }
        }
        if ids.len() > MAX_LEGACY_URL_COMPLETION_CANDIDATES.saturating_sub(self.candidates.len()) {
            return Err(RegisterError::LimitExceeded);
        }

        let issued_from = self.candidates.len();
        for id in ids {
            self.candidates.push(Candidate {
                server_name: identity.source.server_name.to_owned(),
                elicitation_id: (*id).to_owned(),
                runtime_generation: identity.runtime_generation,
                connection_generation: identity.source.connection_generation,
                client_generation: identity.source.client_generation,
                auth_generation: identity.source.auth_generation,
                status: CandidateStatus::Issued,
            });
        }

        self.prune_early(now_ms, tracer);
        let Some(generation) = window_generation else {
            return Ok(());
        };
        self.claim_held(generation, issued_from);
        Ok(())
    }

    fn claim_held(&mut self, window_generation: u64, issued_from: usize) {
        let mut index = 0;
        while index < self.early.len() {
            let pending = &self.early[index];
            if pending.window_generation != window_generation {
                index += 1;
                continue;
            }
            let wire = WireCompletionIdentity {
                server_name: &pending.server_name,
                elicitation_id: &pending.elicitation_id,
                runtime_generation: pending.runtime_generation,
                connection_generation: pending.connection_generation,
                client_generation: pending.client_generation,
                auth_generation: pending.auth_generation,
            };
            let matched = self.candidates[issued_from..]
                .iter()
                .position(|candidate| candidate.matches_wire(&wire));
            let Some(offset) = matched else {
                index += 1;
                continue;
            };
            self.candidates[issued_from + offset].status = if pending.logout_fenced {
                CandidateStatus::LogoutFenced
            } else {
                CandidateStatus::Early
            };
            self.early.swap_remove(index);
        }
    }

    /// Whether an answer to this elicitation is already in hand.
    #[must_use]
    pub fn early_recorded(&self, origin: &InputOrigin<'_>, elicitation_id: &str) -> bool {
        self.candidates.iter().any(|candidate| {
            matches!(candidate.status, CandidateStatus::Early | CandidateStatus::LogoutFenced)
                && candidate.runtime_generation == origin.runtime_generation
                && candidate.connection_generation == origin.connection_generation
                && candidate.client_generation == origin.client_generation
                && candidate.auth_generation == origin.auth_generation
                && candidate.server_name == origin.server_name
                && candidate.elicitation_id == elicitation_id
        })
    }

    /// Marks the elicitation a notification is about as dealt with.
    pub fn mark_wire_handled(&mut self, completion: &WireCompletionIdentity<'_>) {
        if let Some(candidate) = self
            .candidates
            .iter_mut()
            .find(|candidate| candidate.matches_wire(completion))
        {
            candidate.status = CandidateStatus::Handled;
        }
    }

    /// Marks one of this caller's own elicitations as dealt with.
    pub fn mark_handled(&mut self, origin: &InputOrigin<'_>, elicitation_id: &str) {
        self.mark_wire_handled(&WireCompletionIdentity {
            server_name: origin.server_name,
            elicitation_id,
            runtime_generation: origin.runtime_generation,
            connection_generation: origin.connection_generation,
            client_generation: origin.client_generation,
            auth_generation: origin.auth_generation,
        });
    }
}

fn cancel(waiter: &Waiter<'_>) {
    waiter.signal().set_status(LegacyUrlCompletionStatus::Cancelled);
    waiter.signal().wake();
}

/// Which registration one waiter is.
///
/// Here the registration owns the waiter, so what the caller keeps is a number that stays right
/// when other waiters come and go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WaiterToken(u64);

struct Registration<'wait> {
    token: WaiterToken,
    waiter: Waiter<'wait>,
}

/// Everybody currently waiting on a legacy URL interaction.
///
/// Nothing here runs on a thread of its own, so the waiters are owned outright and a caller
/// gets its own back when it stops waiting.
#[derive(Debug)]
pub struct Waiters<'wait> {
    pending: Vec<Registration<'wait>>,
    next_token: u64,
}

impl std::fmt::Debug for Registration<'_> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("Registration")
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl Default for Waiters<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'wait> Waiters<'wait> {
    /// Nobody waiting on anything.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
            next_token: 1,
        }
    }

    /// How many groups are being waited on.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Whether nobody is waiting.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Takes a waiter on, reporting what to hand back to get it again.
    ///
    /// Two waiters on the same elicitation of the same connection are refused,
    /// because an answer would have to close both and only one of them asked.
    pub fn register(&mut self, waiter: Waiter<'wait>) -> Result<WaiterToken, RegisterError> {
        if self.pending.len() >= MAX_PENDING_LEGACY_URL_WAITERS {
            return Err(RegisterError::LimitExceeded);
        }
        let clashes = self.pending.iter().any(|pending| {
            pending.waiter.binding.server_name == waiter.binding.server_name
                && pending.waiter.binding.connection_generation == waiter.binding.connection_generation
                && pending
                    .waiter
                    .ids()
                    .iter()
                    .any(|pending_id| waiter.ids().contains(pending_id))
        });
        if clashes {
            return Err(RegisterError::DuplicateElicitationId);
        }
        let token = WaiterToken(self.next_token);
        self.next_token = self
            .next_token
            .checked_add(1)
            .ok_or(RegisterError::GenerationExhausted)?;
        self.pending.push(Registration { token, waiter });
        Ok(token)
    }

    /// Tells everybody waiting on one connection that they will not be answered.
    pub fn cancel_for_server(&self, server_name: &str, connection_generation: u64) {
        for pending in &self.pending {
            if pending.waiter.binding.server_name != server_name
                || pending.waiter.binding.connection_generation != connection_generation
            {
                continue;
            }
            cancel(&pending.waiter);
        }
    }

    /// Tells everybody waiting on anything that they will not be answered.
    pub fn cancel_everybody(&self) {
        for pending in &self.pending {
            cancel(&pending.waiter);
        }
    }

    /// Stops waiting, and hands the waiter back with whatever it recorded.
    pub fn unregister(&mut self, token: WaiterToken) -> Option<Waiter<'wait>> {
        let index = self.pending.iter().position(|pending| pending.token == token)?;
        Some(self.pending.swap_remove(index).waiter)
    }

    /// The waiter a token stands for, while it is still registered.
    #[must_use]
    pub fn get(&self, token: WaiterToken) -> Option<&Waiter<'wait>> {
        self.pending
            .iter()
            .find(|pending| pending.token == token)
            .map(|pending| &pending.waiter)
    }

    fn get_mut(&mut self, token: WaiterToken) -> Option<&mut Waiter<'wait>> {
        self.pending
            .iter_mut()
            .find(|pending| pending.token == token)
            .map(|pending| &mut pending.waiter)
    }

    /// Records an answer against whichever waiter it belongs to.
    ///
    /// At most one waiter takes it: a group that already recorded it is settled
    /// as far as that elicitation goes, and no two groups may hold the same one.
    pub fn record(&mut self, completion: &LegacyUrlCompletionIdentity<'_>, now_ms: i64) -> bool {
        self.pending
            .iter_mut()
            .any(|pending| pending.waiter.apply(completion, now_ms))
    }

    /// Records an answer that came off the wire.
    ///
    /// A notification carries no catalog generation, so the waiter's own is
    /// used. Nothing is decided by it here: the snapshot the call was planned
    /// against is checked again before the call is retried.
    ///
    /// What is reported is whether a waiter owned the notification, not whether
    /// anything changed: a group that already recorded this elicitation still
    /// owns it, and the notification is not somebody else's to try.
    pub fn record_from_wire(&mut self, completion: &WireCompletionIdentity<'_>, now_ms: i64) -> bool {
        let Some(pending) = self
            .pending
            .iter_mut()
            .find(|pending| pending.waiter.targets(completion))
        else {
            return false;
        };
        pending.waiter.apply(
            &LegacyUrlCompletionIdentity {
                server_name: completion.server_name,
                elicitation_id: completion.elicitation_id,
                runtime_generation: completion.runtime_generation,
                connection_generation: completion.connection_generation,
                client_generation: completion.client_generation,
                catalog_generation: pending.waiter.binding.catalog_generation,
                auth_generation: completion.auth_generation,
            },
            now_ms,
        );
        true
    }

    /// Whether somebody still waiting has already recorded this answer.
    ///
    /// A waiter that was given up on is not consulted: what it recorded is not
    /// going anywhere.
    #[must_use]
    pub fn completion_recorded(&self, origin: &InputOrigin<'_>, elicitation_id: &str) -> bool {
        self.pending.iter().any(|pending| {
            let waiter = &pending.waiter;
            if waiter.signal().status() == LegacyUrlCompletionStatus::Cancelled {
                return false;
            }
            let binding = &waiter.binding;
            if binding.server_name != origin.server_name
                || binding.runtime_generation != origin.runtime_generation
                || binding.connection_generation != origin.connection_generation
                || binding.client_generation != origin.client_generation
                || binding.catalog_generation != origin.catalog_generation
                || binding.auth_generation != origin.auth_generation
            {
                return false;
            }
            waiter
                .ids()
                .iter()
                .zip(waiter.completed())
                .any(|(id, completed)| *completed && *id == elicitation_id)
        })
    }
}

impl LegacyUrlRegistry {
    /// Takes a waiter on and hands it whatever already arrived for it.
    pub fn register_waiter<'wait>(
        &mut self,
        waiters: &mut Waiters<'wait>,
        waiter: Waiter<'wait>,
        now_ms: i64,
    ) -> Result<WaiterToken, RegisterError> {
        let token = waiters.register(waiter)?;
        self.replay_early(waiters, token, now_ms);
        Ok(token)
    }

    /// Takes a waiter on only while what it is waiting for still exists.
    ///
    /// A waiter whose connection is gone is refused outright. A waiter whose
    /// credentials are being given up is only taken on when every one of its
    /// elicitations was already issued and not yet dealt with, and what arrived
    /// for it is fenced rather than replayed: an answer obtained under
    /// credentials that are being dropped is not an answer to act on.
    pub fn register_current_waiter<'wait>(
        &mut self,
        waiters: &mut Waiters<'wait>,
        waiter: Waiter<'wait>,
        runtime: RuntimeStatus,
        server: Option<&McpServer>,
        now_ms: i64,
    ) -> Result<WaiterToken, RegisterError> {
        let binding = waiter.binding;
        let check = SourceCheck {
            status: runtime,
            server,
            identity: SourceIdentity {
                source: NotificationSource {
                    server_name: binding.server_name,
                    connection_generation: binding.connection_generation,
                    client_generation: binding.client_generation,
                    auth_generation: binding.auth_generation,
                },
                runtime_generation: binding.runtime_generation,
            },
        };
        let state = source_state(&check);
        match state {
            SourceState::Stale => return Err(RegisterError::Cancelled),
            SourceState::LogoutFenced if !self.waiter_admitted(&waiter) => {
                return Err(RegisterError::Cancelled);
            }
            SourceState::LogoutFenced | SourceState::Current => {}
        }
        let token = waiters.register(waiter)?;
        if state.current() {
            self.replay_early(waiters, token, now_ms);
        } else {
            self.fence_early(waiters, token);
        }
        Ok(token)
    }

    fn waiter_admitted(&self, waiter: &Waiter<'_>) -> bool {
        if waiter.ids().is_empty() {
            return false;
        }
        waiter.ids().iter().all(|id| {
            self.candidates.iter().any(|candidate| {
                candidate.status != CandidateStatus::Handled && candidate.matches_waiter_id(waiter, id)
            })
        })
    }

    fn fence_early<'wait>(&mut self, waiters: &Waiters<'wait>, token: WaiterToken) {
        let Some(waiter) = waiters.get(token) else {
            return;
        };
        for candidate in &mut self.candidates {
            if candidate.status != CandidateStatus::Early {
                continue;
            }
            if waiter.ids().iter().any(|id| candidate.matches_waiter_id(waiter, id)) {
                candidate.status = CandidateStatus::LogoutFenced;
            }
        }
    }

    fn replay_early<'wait>(&mut self, waiters: &mut Waiters<'wait>, token: WaiterToken, now_ms: i64) {
        let Some(waiter) = waiters.get_mut(token) else {
            return;
        };
        for index in 0..self.candidates.len() {
            let candidate = &self.candidates[index];
            if !matches!(candidate.status, CandidateStatus::Early | CandidateStatus::LogoutFenced) {
                continue;
            }
            let Some(id) = waiter.ids().iter().find(|id| candidate.matches_waiter_id(waiter, id)) else {
                continue;
            };
            let completion = LegacyUrlCompletionIdentity {
                server_name: candidate.server_name.as_str(),
                elicitation_id: id,
                runtime_generation: candidate.runtime_generation,
                connection_generation: candidate.connection_generation,
                client_generation: candidate.client_generation,
                catalog_generation: waiter.binding.catalog_generation,
                auth_generation: candidate.auth_generation,
            };
            waiter.apply(&completion, now_ms);
            self.candidates[index].status = CandidateStatus::Handled;
        }
    }
}

#[cfg(test)]
mod tests;
