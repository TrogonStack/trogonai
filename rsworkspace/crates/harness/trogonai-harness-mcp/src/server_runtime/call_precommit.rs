//! The guard a transport holds while it commits one call's bytes to a server.
//!
//! A call is planned against a catalog: the tool it names, the resource it
//! reads or the prompt it fetches was in the catalog when the caller chose it.
//! Between choosing and sending, that catalog can be replaced. The precommit is
//! the last look before the bytes go out, and it refuses the send rather than
//! letting a call reach a server that is no longer offering what was asked for.
//!
//! There are two of these because there are two catalogs. A tool call is
//! committed against the tool catalog, and a resource read, template listing or
//! prompt fetch is committed against the feature catalog it came out of. What
//! they check is otherwise the same, so the checking is written once.

use std::sync::atomic::AtomicBool;

use trogonai_harness_host::Clock;

use crate::access_policy::Target;
use crate::contract::PrecommitGuard;
use crate::operation_control::{OperationControl, OperationHaltedError};
use crate::runtime::Access;
use crate::server_runtime::access_guard::{AccessError, ServerAccessPrecommit};
use crate::stdio::elapsed_millis;

/// Which of a server's two catalogs a call was planned against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogSubject {
    /// The resource, template or prompt catalogs.
    Feature,
    /// The tool catalog.
    Tool,
}

impl std::fmt::Display for CatalogSubject {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Feature => "feature",
            Self::Tool => "tool",
        })
    }
}

/// Why a call was not allowed to reach the server.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PrecommitRefusedError {
    /// The call ran out of time, or somebody gave up on it.
    #[error(transparent)]
    Halted(#[from] OperationHaltedError),
    /// The authority the call was admitted under no longer reaches the server.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// The catalog the call was planned against has been replaced.
    #[error("the server's {0} catalog changed before the request was committed")]
    CatalogChanged(CatalogSubject),
}

/// The name this error type had before error types carried the `Error` suffix.
pub type PrecommitRefused = PrecommitRefusedError;

/// What one call is committed under.
#[derive(Clone, Copy)]
pub struct CallCommitment<'call> {
    /// The authority the call was admitted under.
    pub access: Access<'call>,
    /// Which generation of the runtime admitted it.
    pub runtime_generation: u64,
    /// What the call is reaching for.
    pub target: Target<'call>,
    /// The runtime's retirement flag.
    pub retiring: Option<&'call AtomicBool>,
    /// When the call runs out of time, and who may give up on it.
    pub control: OperationControl<'call>,
    /// What the deadline is read against.
    pub clock: &'call dyn Clock,
    /// Whether the change subscription has seen the catalog the call was
    /// planned against go out of date.
    pub invalidated: bool,
}

impl std::fmt::Debug for CallCommitment<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallCommitment")
            .field("runtime_generation", &self.runtime_generation)
            .field("target", &self.target)
            .field("invalidated", &self.invalidated)
            .finish_non_exhaustive()
    }
}

/// Everything both guards check, and the authority both of them hold.
struct CommitCheck<'call> {
    authority: ServerAccessPrecommit<'call>,
    control: OperationControl<'call>,
    clock: &'call dyn Clock,
    invalidated: bool,
    subject: CatalogSubject,
}

impl std::fmt::Debug for CommitCheck<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CommitCheck")
            .field("authority", &self.authority)
            .field("invalidated", &self.invalidated)
            .field("subject", &self.subject)
            .finish_non_exhaustive()
    }
}

impl<'call> CommitCheck<'call> {
    const fn new(commitment: CallCommitment<'call>, subject: CatalogSubject) -> Self {
        Self {
            authority: ServerAccessPrecommit::new(
                commitment.access,
                commitment.runtime_generation,
                commitment.target,
                commitment.retiring,
            ),
            control: commitment.control,
            clock: commitment.clock,
            invalidated: commitment.invalidated,
            subject,
        }
    }

    async fn acquire(&self) -> Result<(), PrecommitRefusedError> {
        self.control.check(elapsed_millis(self.clock))?;
        PrecommitGuard::acquire(&&self.authority).await?;
        if self.invalidated {
            self.release();
            return Err(PrecommitRefusedError::CatalogChanged(self.subject));
        }
        Ok(())
    }

    fn release(&self) {
        PrecommitGuard::release(&&self.authority);
    }
}

/// The guard a transport holds while it commits one feature request.
///
/// A resource read, a template listing and a prompt fetch are all committed
/// against the feature catalog the caller picked what it asked for out of.
#[derive(Debug)]
pub struct FeaturePrecommit<'call> {
    check: CommitCheck<'call>,
}

impl<'call> FeaturePrecommit<'call> {
    /// A guard over one feature call.
    #[must_use]
    pub const fn new(commitment: CallCommitment<'call>) -> Self {
        Self {
            check: CommitCheck::new(commitment, CatalogSubject::Feature),
        }
    }

    /// Whether the guard is currently holding a resolved authority.
    #[must_use]
    pub fn holds_authority(&self) -> bool {
        self.check.authority.holds_authority()
    }
}

#[async_trait::async_trait(?Send)]
impl PrecommitGuard for &FeaturePrecommit<'_> {
    type Error = PrecommitRefusedError;

    async fn acquire(&self) -> Result<(), Self::Error> {
        self.check.acquire().await
    }

    fn release(&self) {
        self.check.release();
    }
}

/// The guard a transport holds while it commits one tool call.
#[derive(Debug)]
pub struct ToolPrecommit<'call> {
    check: CommitCheck<'call>,
}

impl<'call> ToolPrecommit<'call> {
    /// A guard over one tool call.
    #[must_use]
    pub const fn new(commitment: CallCommitment<'call>) -> Self {
        Self {
            check: CommitCheck::new(commitment, CatalogSubject::Tool),
        }
    }

    /// Whether the guard is currently holding a resolved authority.
    #[must_use]
    pub fn holds_authority(&self) -> bool {
        self.check.authority.holds_authority()
    }
}

#[async_trait::async_trait(?Send)]
impl PrecommitGuard for &ToolPrecommit<'_> {
    type Error = PrecommitRefusedError;

    async fn acquire(&self) -> Result<(), Self::Error> {
        self.check.acquire().await
    }

    fn release(&self) {
        self.check.release();
    }
}

#[cfg(test)]
mod tests;
