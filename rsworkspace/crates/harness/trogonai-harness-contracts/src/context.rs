//! Context vocabulary shared without naming a provider implementation.

mod constants;
pub use constants::EMPTY_CONTEXT_PROVIDER_ID;

/// One entry a call or a turn is about.
///
/// The path is the resolved one the permission boundary would be asked about, not the one the
/// model wrote, because that is the entry the context would have to carry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ApplicableTarget {
    /// Where the entry is.
    pub path: String,
    /// What sort of entry it is.
    pub kind: crate::TargetEntryKind,
}

#[cfg(test)]
mod tests;
