//! Shared vocabulary for project-context gathering.

mod constants;
pub use constants::{OMISSION_SOURCE_PREFIX_BYTES, PROJECT_INSTRUCTION_GUIDANCE, RETAINED_OMISSION_COUNT, TRIM_CHARS};

#[cfg(test)]
mod tests;
