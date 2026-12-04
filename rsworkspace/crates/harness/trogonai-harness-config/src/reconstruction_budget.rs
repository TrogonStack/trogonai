//! Work admitted while project instructions are reconstructed from a checkpoint.

mod constants;
pub use constants::{RECONSTRUCTION_CANDIDATE_LIMIT, RECONSTRUCTION_READ_LIMIT};

/// Whether one more rule file may join the reconstruction walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconstructionAdmission {
    /// The source was not seen before and fit under the candidate cap.
    Admitted,
    /// The source was already recorded.
    Duplicate,
    /// The candidate cap is full.
    Exhausted,
}

/// How much bounded reconstruction work has been admitted so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconstructionBudget {
    sources: Vec<String>,
    admitted_read_bytes: usize,
}

impl ReconstructionBudget {
    /// Records `source` if it is new and the candidate cap is not full.
    pub fn admit_candidate(&mut self, source: &str) -> ReconstructionAdmission {
        if self.sources.iter().any(|seen| seen == source) {
            return ReconstructionAdmission::Duplicate;
        }
        if self.sources.len() == RECONSTRUCTION_CANDIDATE_LIMIT {
            return ReconstructionAdmission::Exhausted;
        }
        self.sources.push(source.to_owned());
        ReconstructionAdmission::Admitted
    }

    /// Reserves the bytes validation and prefix reads would charge.
    pub fn admit_reads(&mut self, validation_bytes: usize, prefix_bytes: usize) -> bool {
        let remaining = RECONSTRUCTION_READ_LIMIT.saturating_sub(self.admitted_read_bytes);
        if validation_bytes > remaining {
            return false;
        }
        let prefix_room = remaining - validation_bytes;
        if prefix_bytes > prefix_room {
            return false;
        }
        self.admitted_read_bytes = self
            .admitted_read_bytes
            .saturating_add(validation_bytes)
            .saturating_add(prefix_bytes);
        true
    }

    /// How many bytes of read work have been reserved.
    #[must_use]
    pub const fn admitted_read_bytes(&self) -> usize {
        self.admitted_read_bytes
    }
}

/// Whether this build loads project instruction files from disk.
///
/// Wasm hosts have no instruction files to read, so reconstruction skips home
/// probes and keeps client omissions instead.
#[must_use]
pub const fn loads_project_instruction_files() -> bool {
    !cfg!(target_arch = "wasm32")
}

#[cfg(test)]
mod tests;
