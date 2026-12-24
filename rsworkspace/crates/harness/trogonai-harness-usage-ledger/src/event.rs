//! The events the profile ledger records, and which generations and models it accepts.

use crate::constants::MAX_MODEL_BYTES;

use trogonai_harness_types::{GenerationRecord, ModelId};

/// Something worth telling the profile ledger about.
#[derive(Debug, Clone, PartialEq)]
pub enum ProfileEvent {
    /// A generation the runtime has the full account of.
    Generation(GenerationRecord),
}

/// Whether a model slug is one a report will print.
///
/// Everything else those two checked is carried by the types now; a slug is still a slug,
/// because [`ModelId`] is any non-empty string and a report puts this one on a terminal.
#[must_use]
pub(crate) fn is_reportable_model(model: &ModelId) -> bool {
    is_bounded_label(model.as_str(), MAX_MODEL_BYTES)
}

/// Non-empty printable ASCII with no spaces, no longer than `max`: what may go on a terminal
/// unescaped and cannot be read as two words.
fn is_bounded_label(raw: &str, max: usize) -> bool {
    !raw.is_empty() && raw.len() <= max && raw.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Whether a generation is one a report can account for.
///
/// The identity, the cost and the token counts all carry their own validity now, so what is
/// left is the model slug and a creation time that is not before the epoch.
#[must_use]
pub(crate) fn is_reportable(record: &GenerationRecord) -> bool {
    record.created_at.as_millis() >= 0 && is_reportable_model(&record.model)
}
