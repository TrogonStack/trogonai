/// What retiring an attempt's repository did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageRetireOutcome {
    /// Nothing was published, or it was already gone.
    Absent,
    /// This many manifests were deleted.
    Deleted(usize),
    /// The registry does not allow deleting manifests (HTTP 405), so this many tags stay. It is
    /// best effort: the registry's own garbage collection or retention has to reap them.
    DeleteUnsupported { tags: usize },
}
