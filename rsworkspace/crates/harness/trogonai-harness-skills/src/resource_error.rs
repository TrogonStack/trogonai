//! Why a skill's file could not be read.

use trogonai_harness_host::FsError;

/// Why a skill resource could not be handed over.
///
/// Each arm says what happened rather than naming the error, because the one
/// caller that turns this into text is a tool whose text goes to the model. The
/// reference prints `@errorName`, which reads as `FileNotFound` at the far end
/// and leaves the model to guess whether the skill, the resource, or the path
/// was the thing that was wrong.
#[derive(Debug, thiserror::Error)]
pub enum SkillResourceError {
    /// The name does not describe a file inside the skill's own directory.
    #[error("the resource name does not point inside the skill's own directory")]
    InvalidPath,
    /// The name reached something that is not a plain file.
    #[error("the resource name does not reach a file")]
    NotAFile,
    /// The file is larger than this machine can address.
    #[error("the resource is larger than this machine can address")]
    TooLarge,
    /// The file is not text, so relaying it would corrupt the conversation.
    #[error("the resource is not text")]
    Binary,
    /// The skill's primary file changed after it was validated.
    #[error("the skill resource changed after validation")]
    ResourceChanged,
    /// The file system refused or failed.
    #[error("the resource could not be read: {0}")]
    Unreadable(FsError),
    /// The caller stopped the read before it finished.
    #[error("the call was cancelled while the resource was being read")]
    Cancelled,
}

impl From<FsError> for SkillResourceError {
    fn from(error: FsError) -> Self {
        Self::Unreadable(error)
    }
}
