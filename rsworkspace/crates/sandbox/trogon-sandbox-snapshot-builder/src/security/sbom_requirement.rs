/// Whether the pipeline can finish when a bill of materials cannot be generated.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum SbomRequirement {
    /// A generation failure fails the pipeline.
    Required,
    /// A generation failure is logged and the snapshot is published without a bill of materials.
    Optional,
}

impl SbomRequirement {
    /// Reads the operator's explicit `allow missing` choice, where the unset choice is
    /// [`SbomRequirement::Required`].
    pub fn from_allow_missing(allow_missing: bool) -> Self {
        if allow_missing { Self::Optional } else { Self::Required }
    }
}
