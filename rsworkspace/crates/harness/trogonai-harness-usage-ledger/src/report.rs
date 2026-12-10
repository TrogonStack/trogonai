//! The events the profile ledger records, and which generations and models it accepts.

use crate::constants::MAX_MODEL_BYTES;

use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{GenerationRecord, ModelId};

/// Why a window stopped being fully accountable, and when.
///
/// Only the two answers that say something went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IncidentKind {
    /// A generation identity was recorded but never given a cost.
    Pending,
    /// Billing may have happened with no recoverable record.
    Incomplete,
}

impl IncidentKind {
    /// The name this goes by on disk.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Incomplete => "incomplete",
        }
    }

    /// Reads a name back off disk.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Pending, Self::Incomplete]
            .into_iter()
            .find(|kind| kind.label() == text)
    }
}

/// One moment at which a window lost its account of itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Incident {
    /// When it happened.
    pub occurred_at: UnixMillis,
    /// What was lost.
    pub kind: IncidentKind,
}

impl Incident {
    /// Whether this incident is one a report may be handed.
    ///
    /// What kind of incident it is has become the type's business, so all that is left is the
    /// moment.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.occurred_at.as_millis() >= 0
    }
}

/// A generation the runtime knows the identity of and not yet the cost of.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PendingMarker {
    /// Which generation.
    pub id: trogonai_harness_types::GenerationId,
    /// When the runtime first saw it.
    pub observed_at: UnixMillis,
}

impl PendingMarker {
    /// Whether this marker is one a report may be handed.
    ///
    /// The identity carries its own validity, so all that is left is the moment.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.observed_at.as_millis() >= 0
    }
}

/// Something worth telling the profile ledger about.
#[derive(Debug, Clone, PartialEq)]
pub enum ProfileEvent {
    /// A generation the runtime has the full account of.
    Generation(GenerationRecord),
    /// A generation the runtime has only the identity of.
    Pending(PendingMarker),
    /// A moment the account broke.
    Incident(Incident),
}

/// Whether a model slug is one a report will print.
///
/// Everything else those two checked is carried by the types now; a slug is still a slug,
/// because [`ModelId`] is any non-empty string and a report puts this one on a terminal.
#[must_use]
pub fn is_reportable_model(model: &ModelId) -> bool {
    is_bounded_label(model.as_str(), MAX_MODEL_BYTES)
}

/// Non-empty printable ASCII with no spaces, no longer than `max`: what may go on a terminal
/// unescaped and cannot be read as two words.
pub(crate) fn is_bounded_label(raw: &str, max: usize) -> bool {
    !raw.is_empty() && raw.len() <= max && raw.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Whether a generation is one a report can account for.
///
/// The identity, the cost and the token counts all carry their own validity now, so what is
/// left is the model slug and a creation time that is not before the epoch.
#[must_use]
pub fn is_reportable(record: &GenerationRecord) -> bool {
    record.created_at.as_millis() >= 0 && is_reportable_model(&record.model)
}

#[cfg(test)]
mod tests;
