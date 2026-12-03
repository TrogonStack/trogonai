//! What came of one thing the manager was asked to do.

use trogonai_harness_types::{BoundOperationId, SessionId};

use crate::fingerprint::{OperationFingerprint, RequestFingerprint};
use crate::name::OperationId;

/// What an operation turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutcomeCode {
    /// A child was started.
    Created,
    /// Something was queued for one.
    MessageQueued,
    /// One was moved under a different parent.
    RelationshipChanged,
    /// What one is was changed.
    Configured,
    /// One moved through its lifecycle.
    LifecycleChanged,
    /// One reported reaching a named point.
    MilestoneEmitted,
}

impl OutcomeCode {
    /// The spelling this outcome is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::MessageQueued => "message_queued",
            Self::RelationshipChanged => "relationship_changed",
            Self::Configured => "configured",
            Self::LifecycleChanged => "lifecycle_changed",
            Self::MilestoneEmitted => "milestone_emitted",
        }
    }

    /// What the model is told after a receipt with this outcome, when the
    /// receipt alone would leave it guessing.
    ///
    /// Every host runs a child's turn inside the call that started it, and
    /// what the child reports reaches the parent at its next step unasked, so
    /// a model that polls after a create or a send only burns steps.
    #[must_use]
    pub const fn guidance(self) -> Option<&'static str> {
        match self {
            Self::Created | Self::MessageQueued => Some(
                "Its reports reach you on their own once this call returns; don't poll with inspect or a shell sleep.",
            ),
            Self::RelationshipChanged | Self::Configured | Self::LifecycleChanged | Self::MilestoneEmitted => None,
        }
    }
}

/// Who an operation id was issued on behalf of.
///
/// Manager metadata. These are never read out of a command a model sent: a
/// model that could name its own issuance domain could replay a human's
/// operation as though it were its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationIdentitySource {
    /// A model asked for it.
    Model,
    /// A person asked for it.
    Human,
}

impl OperationIdentitySource {
    /// The spelling this source is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Human => "human",
        }
    }
}

/// Which issuer an operation id came from.
///
/// Each issuer replays independently, so two ids from different authorities are
/// never the same operation however alike they look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationIdentityAuthority {
    /// This process issued it and nothing outside this process knows it.
    ProcessLocal,
    /// The manager issued it and it outlives this process.
    Manager,
}

impl OperationIdentityAuthority {
    /// The spelling this authority is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ProcessLocal => "process_local",
            Self::Manager => "manager",
        }
    }
}

impl From<trogonai_harness_types::operation::OperationSource> for OperationIdentitySource {
    fn from(source: trogonai_harness_types::operation::OperationSource) -> Self {
        match source {
            trogonai_harness_types::operation::OperationSource::Model => Self::Model,
            trogonai_harness_types::operation::OperationSource::Human => Self::Human,
        }
    }
}

impl From<OperationIdentitySource> for trogonai_harness_types::operation::OperationSource {
    fn from(source: OperationIdentitySource) -> Self {
        match source {
            OperationIdentitySource::Model => Self::Model,
            OperationIdentitySource::Human => Self::Human,
        }
    }
}

impl From<trogonai_harness_types::operation::OperationAuthority> for OperationIdentityAuthority {
    fn from(authority: trogonai_harness_types::operation::OperationAuthority) -> Self {
        match authority {
            trogonai_harness_types::operation::OperationAuthority::ProcessLocal => Self::ProcessLocal,
            trogonai_harness_types::operation::OperationAuthority::Manager => Self::Manager,
        }
    }
}

/// One issuance domain at one point in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BoundOperationIdentity {
    /// Who it was issued on behalf of.
    pub source: OperationIdentitySource,
    /// Which replay window it falls within.
    pub epoch: u64,
    /// Which issuer it came from.
    pub authority: OperationIdentityAuthority,
}

impl BoundOperationIdentity {
    /// The issuance domain this operation id was written under, if it carries
    /// one.
    ///
    /// An id that does not parse as a bound one is a legacy id: it belongs to
    /// no domain, so there is nothing here to answer with.
    #[must_use]
    pub fn of(id: &OperationId) -> Option<Self> {
        let bound = BoundOperationId::parse(id.as_str())?;
        Some(Self {
            source: bound.source().into(),
            epoch: bound.epoch(),
            authority: bound.authority().into(),
        })
    }
}

/// Which issuance domain a receipt was written under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReceiptIdentity {
    /// Who the operation was issued on behalf of.
    pub source: OperationIdentitySource,
    /// Which replay window it fell within.
    pub epoch: u64,
}

/// What one operation did, recorded so that doing it twice does it once.
///
/// Both fingerprints are kept rather than one: the request fingerprint says two
/// callers asked for the same thing, and the effect fingerprint says the same
/// thing was done about it. An operation replayed after a crash matches on the
/// first and is expected to reproduce the second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationReceipt {
    /// What this operation is called.
    pub id: OperationId,
    /// What was asked for.
    pub request_fingerprint: RequestFingerprint,
    /// What was done about it.
    pub fingerprint: OperationFingerprint,
    /// What it turned out to be.
    pub code: OutcomeCode,
    /// Which child it was about.
    pub target_id: SessionId,
    /// Which version of that child it left behind.
    pub generation: u64,
    /// Which of that child's events it wrote.
    pub event_sequence: u64,
    /// Which issuance domain it was written under, where one is recorded.
    pub identity: Option<ReceiptIdentity>,
}

#[cfg(test)]
mod tests;
