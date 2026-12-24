//! Host-owned lifetime and validation for future component invocations.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use trogonai_harness_host::CancelToken;
use trogonai_harness_types::{SessionId, ToolCallId, TurnId};

use crate::{Capability, CapabilityAuthority, CapabilityCatalog};

/// Untrusted values arriving at a future WIT adapter boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvocationInput {
    /// Persisted session identity.
    pub session: String,
    /// Turn identity within the session.
    pub turn: u64,
    /// Provider tool call identity, when this invocation is a tool call.
    pub call: Option<String>,
    /// Opaque workspace identities admitted by the host.
    pub workspaces: Vec<String>,
    /// Maximum bytes accepted from the guest.
    pub max_input_bytes: u64,
    /// Maximum bytes returned by the guest.
    pub max_result_bytes: u64,
    /// Relative deadline, measured by the host clock.
    pub deadline_after: Option<Duration>,
}

/// A validated opaque workspace identity. It never carries a native path.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WorkspaceScopeId(String);

impl WorkspaceScopeId {
    fn parse(value: String) -> Result<Self, InvocationError> {
        if value.is_empty()
            || value.len() > 255
            || value.trim() != value
            || value == "."
            || value == ".."
            || value
                .chars()
                .any(|character| character.is_control() || matches!(character, '/' | '\\'))
        {
            return Err(InvocationError::InvalidWorkspace);
        }
        Ok(Self(value))
    }

    /// Returns the opaque identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A non-zero byte ceiling admitted by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ByteBudget(NonZeroU64);

impl ByteBudget {
    fn parse(value: u64) -> Result<Self, InvocationError> {
        NonZeroU64::new(value).map(Self).ok_or(InvocationError::InvalidBudget)
    }

    /// Returns the admitted ceiling.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Values accepted by the host for one invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvocationInfo {
    /// Persisted session identity.
    pub session: SessionId,
    /// Turn identity within the session.
    pub turn: TurnId,
    /// Provider tool call identity, when present.
    pub call: Option<ToolCallId>,
    /// Host-admitted opaque workspace identities.
    pub workspaces: Vec<WorkspaceScopeId>,
    /// Maximum bytes accepted from the guest.
    pub max_input_bytes: ByteBudget,
    /// Maximum bytes returned by the guest.
    pub max_result_bytes: ByteBudget,
}

/// Why the host refused or stopped an invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvocationError {
    /// An identity failed its rich Rust value-object validation.
    InvalidIdentity,
    /// An opaque workspace identity was malformed.
    InvalidWorkspace,
    /// A byte budget was zero.
    InvalidBudget,
    /// The same session, turn, and call are already active.
    Duplicate,
    /// The requested operation is not granted and available.
    Unavailable,
    /// Authority changed after the invocation was minted.
    Revoked,
    /// Cancellation was requested.
    Cancelled,
    /// The host deadline elapsed.
    Deadline,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct InvocationKey {
    session: SessionId,
    turn: TurnId,
    call: Option<ToolCallId>,
}

#[derive(Debug, Default)]
struct InvocationRegistryInner {
    next_id: AtomicU64,
    state: Mutex<InvocationRegistryState>,
}

#[derive(Debug, Default)]
struct InvocationRegistryState {
    active: BTreeMap<InvocationKey, CancelToken>,
    spent: BTreeSet<InvocationKey>,
}

/// Host authority that mints and owns per-call invocation resources.
#[derive(Clone, Debug, Default)]
pub struct InvocationRegistry(Arc<InvocationRegistryInner>);

impl InvocationRegistry {
    /// Validates untrusted values and mints one host-owned invocation.
    pub fn begin(
        &self,
        input: InvocationInput,
        authority: &CapabilityAuthority,
        required: Capability,
    ) -> Result<Invocation, InvocationError> {
        let catalog = authority.snapshot();
        if !catalog.granted(required) || !catalog.available(required) {
            return Err(InvocationError::Unavailable);
        }
        let session = SessionId::new(input.session).map_err(|_| InvocationError::InvalidIdentity)?;
        let call = input
            .call
            .map(ToolCallId::new)
            .transpose()
            .map_err(|_| InvocationError::InvalidIdentity)?;
        let max_input_bytes = ByteBudget::parse(input.max_input_bytes)?;
        let max_result_bytes = ByteBudget::parse(input.max_result_bytes)?;
        let workspaces = input
            .workspaces
            .into_iter()
            .map(WorkspaceScopeId::parse)
            .collect::<Result<Vec<_>, _>>()?;
        let turn = TurnId::new(input.turn);
        let key = InvocationKey {
            session: session.clone(),
            turn,
            call: call.clone(),
        };
        let cancel = CancelToken::new();
        let mut state = self.0.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.spent.contains(&key) {
            return Err(InvocationError::Duplicate);
        }
        state.spent.insert(key.clone());
        state.active.insert(key.clone(), cancel.clone());
        drop(state);
        if !catalog.is_current(authority) {
            self.0
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active
                .remove(&key);
            return Err(InvocationError::Revoked);
        }

        Ok(Invocation {
            id: self.0.next_id.fetch_add(1, Ordering::Relaxed) + 1,
            info: InvocationInfo {
                session,
                turn,
                call,
                workspaces,
                max_input_bytes,
                max_result_bytes,
            },
            deadline: input.deadline_after.map(|duration| Instant::now() + duration),
            required,
            catalog,
            cancel,
            key: Some(key),
            registry: Arc::clone(&self.0),
        })
    }

    /// Cancels every active invocation and releases their registry slots.
    pub fn shutdown(&self) {
        let active = std::mem::take(
            &mut self
                .0
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active,
        );
        for token in active.into_values() {
            token.cancel();
        }
    }
}

/// A non-cloneable host-minted invocation resource.
#[derive(Debug)]
pub struct Invocation {
    id: u64,
    info: InvocationInfo,
    deadline: Option<Instant>,
    required: Capability,
    catalog: CapabilityCatalog,
    cancel: CancelToken,
    key: Option<InvocationKey>,
    registry: Arc<InvocationRegistryInner>,
}

impl Invocation {
    /// Host-local identity for this resource instance.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Validated invocation values.
    #[must_use]
    pub const fn info(&self) -> &InvocationInfo {
        &self.info
    }

    /// Capability snapshot frozen when this invocation was minted.
    #[must_use]
    pub const fn catalog(&self) -> &CapabilityCatalog {
        &self.catalog
    }

    /// Cancellation token shared with async work.
    #[must_use]
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// Requests cancellation of this invocation.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Remaining host-clock deadline after validating the invocation.
    pub fn remaining_deadline(&self, authority: &CapabilityAuthority) -> Result<Option<Duration>, InvocationError> {
        self.ensure_live(authority)?;
        Ok(self
            .deadline
            .map(|deadline| deadline.saturating_duration_since(Instant::now())))
    }

    /// Revalidates cancellation, deadline, and capability generation.
    pub fn ensure_live(&self, authority: &CapabilityAuthority) -> Result<(), InvocationError> {
        if self.cancel.is_cancelled() {
            return Err(InvocationError::Cancelled);
        }
        if self.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(InvocationError::Deadline);
        }
        if !self.catalog.is_current(authority) || !authority.snapshot().available(self.required) {
            return Err(InvocationError::Revoked);
        }
        Ok(())
    }
}

impl Drop for Invocation {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(key) = self.key.take() {
            self.registry
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active
                .remove(&key);
        }
    }
}

#[cfg(test)]
mod tests;
