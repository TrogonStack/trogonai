//! Caps reconstruction work when bounded project context gathering runs.

use trogonai_harness_host::trace::Tracer;

pub use crate::constants::{CANDIDATE_LIMIT, READ_LIMIT};

/// Whether one more rule source may be admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// The source was new and counted.
    Admitted,
    /// The source was already admitted.
    Duplicate,
    /// The candidate cap is full.
    Exhausted,
}

/// Work admitted while reconstructing which project rules apply.
#[derive(Debug, Clone, Default)]
pub struct ReconstructionBudget {
    sources: Vec<String>,
    admitted_read_bytes: usize,
}

impl ReconstructionBudget {
    /// How many distinct rule sources a bounded reconstruction may consider.
    #[must_use]
    pub const fn candidate_limit() -> usize {
        CANDIDATE_LIMIT
    }

    /// How many bytes of validation and prefix reads a bounded reconstruction may charge.
    #[must_use]
    pub const fn read_limit() -> usize {
        READ_LIMIT
    }

    /// Reserves one more rule source, when there is room.
    #[must_use]
    pub fn admit_candidate(&mut self, source: &str, tracer: Option<&Tracer>) -> Admission {
        if self.sources.iter().any(|existing| existing == source) {
            return Admission::Duplicate;
        }
        if self.sources.len() == CANDIDATE_LIMIT {
            if let Some(tracer) = tracer {
                tracer.log(
                    "context",
                    &format!(
                        "reconstruction_work_omitted reason=selection_cap candidates={}",
                        self.sources.len()
                    ),
                );
            }
            return Admission::Exhausted;
        }
        self.sources.push(source.to_owned());
        Admission::Admitted
    }

    /// Reserves both the validation read and the prefix read for one rule file.
    ///
    /// Failed or blank files do not refund work once reserved, matching the
    /// reference.
    #[must_use]
    pub fn admit_reads(&mut self, validation_bytes: usize, prefix_bytes: usize, tracer: Option<&Tracer>) -> bool {
        let remaining = READ_LIMIT.saturating_sub(self.admitted_read_bytes);
        if validation_bytes > remaining || prefix_bytes > remaining.saturating_sub(validation_bytes) {
            if let Some(tracer) = tracer {
                tracer.log(
                    "context",
                    &format!(
                        "reconstruction_work_omitted reason=oversized admitted_read_bytes={} validation_bytes={} prefix_bytes={}",
                        self.admitted_read_bytes, validation_bytes, prefix_bytes
                    ),
                );
            }
            return false;
        }
        self.admitted_read_bytes += validation_bytes + prefix_bytes;
        true
    }

    /// How much read work has already been reserved.
    #[must_use]
    pub const fn admitted_read_bytes(&self) -> usize {
        self.admitted_read_bytes
    }
}

#[cfg(test)]
mod tests;
