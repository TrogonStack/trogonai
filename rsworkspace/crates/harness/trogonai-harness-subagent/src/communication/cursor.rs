//! How far each reader has got, and what was thrown away underneath it.

use std::num::NonZeroU64;

use trogonai_harness_types::SessionId;

use super::delivery::DeliveryKind;
use super::text::ConsumerId;

/// Which of the two views of a child's deliveries a reader is reading.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Projection {
    /// Everything, for somebody watching.
    #[default]
    Human,
    /// What the parent model is shown at a turn boundary.
    ParentTurn,
}

impl Projection {
    /// The spelling this view is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::ParentTurn => "parent_turn",
        }
    }

    /// Whether this view shows that kind of delivery at all.
    ///
    /// The parent model is not shown tool activity: it is watching what its
    /// child decided, not how the child got there, and a turn boundary is
    /// expensive enough without it.
    #[must_use]
    pub const fn shows(self, kind: DeliveryKind) -> bool {
        match self {
            Self::Human => true,
            Self::ParentTurn => !matches!(kind, DeliveryKind::ToolActivity),
        }
    }
}

/// A message a reader has read part of.
///
/// Here they are one thing that is either there or not, so the rule holds by construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PartialMessage {
    /// The delivery the reader is part-way through.
    pub sequence: NonZeroU64,
    /// How far into its content the reader has got.
    pub offset: NonZeroU64,
}

/// How far one reader has got through one target's deliveries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumerCursor {
    /// What the reader is called.
    pub consumer_id: ConsumerId,
    /// The session whose deliveries it is reading.
    pub target_id: SessionId,
    /// Which view it is reading.
    pub projection: Projection,
    /// The last sequence it acknowledged.
    pub acknowledged_sequence: u64,
    /// The message it is part-way through, when it is part-way through one.
    pub partial: Option<PartialMessage>,
    /// Whether something it had not read yet was thrown away.
    pub stale: bool,
}

/// How far eviction has run under one target.
///
/// Kept per target rather than per record because two readers of the same child
/// can be reading different sessions' deliveries, and losing something under one
/// of them says nothing about the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionTarget {
    /// The session whose deliveries were thrown away.
    pub target_id: SessionId,
    /// The last sequence lost from the view somebody watches.
    pub human_evicted_through: u64,
    /// The last sequence lost from the view the parent model is shown.
    pub parent_turn_evicted_through: u64,
}

impl RetentionTarget {
    /// How far eviction has run in one view.
    #[must_use]
    pub const fn evicted_through(&self, projection: Projection) -> u64 {
        match projection {
            Projection::Human => self.human_evicted_through,
            Projection::ParentTurn => self.parent_turn_evicted_through,
        }
    }
}
