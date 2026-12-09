/// Why a staged credential command cannot be decided.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StageCommandError {
    #[error("the staged credential stream does not exist")]
    Missing,
    #[error("the staged credential stream already exists")]
    AlreadyExists,
    #[error("the credential is not an open staged bundle")]
    NotStaged,
    #[error("the staged bundle already carries promotion protection")]
    Protected,
    #[error("the staged command was already applied")]
    AlreadyApplied,
    #[error("the staged command belongs to another SecretRef or custody parent")]
    ScopeMismatch,
    #[error("the staged command is invalid: {0}")]
    Invalid(String),
}

/// Why staged custody could not answer a request.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StageError {
    #[error("the caller is not admitted for staged custody")]
    Denied,
    #[error("the staged bundle does not exist")]
    NotFound,
    #[error("the staged bundle changed concurrently")]
    Conflict,
    #[error("staged custody refused the operation: {0}")]
    Refused(String),
    #[error("the staged custody request is invalid: {0}")]
    Invalid(String),
    #[error("staged custody is unavailable: {0}")]
    Unavailable(String),
    #[error("the staged custody outcome is unknown: {0}")]
    OutcomeUnknown(String),
    #[error("the tenant key refused the staged material")]
    KeyDenied,
    #[error("staged material failed its integrity checks")]
    Integrity,
    #[error("staged custody is throttled")]
    Throttled,
}

impl From<StageCommandError> for StageError {
    fn from(error: StageCommandError) -> Self {
        match error {
            StageCommandError::Missing => Self::NotFound,
            StageCommandError::AlreadyExists | StageCommandError::AlreadyApplied => Self::Refused(error.to_string()),
            StageCommandError::NotStaged | StageCommandError::Protected | StageCommandError::ScopeMismatch => {
                Self::Refused(error.to_string())
            }
            StageCommandError::Invalid(message) => Self::Invalid(message),
        }
    }
}

/// Why the staged stream store could not answer.
#[derive(Debug, thiserror::Error)]
pub enum StageStoreError {
    #[error("the staged credential stream id is invalid: {0}")]
    InvalidStreamId(String),
    #[error("could not read the staged credential history: {0}")]
    Read(String),
    #[error("could not append the staged credential history: {0}")]
    Append(String),
    #[error("the staged credential history advanced concurrently")]
    Conflict,
    #[error("could not decode the staged credential history: {0}")]
    Decode(String),
    #[error("could not fold the staged credential history: {0}")]
    Evolve(String),
    #[error("the staged credential history contains an unsupported event")]
    UnsupportedEvent,
    #[error("the staged credential history belongs to another SecretRef or custody parent")]
    ScopeMismatch,
    #[error("the staged credential command was rejected: {0}")]
    Command(#[from] StageCommandError),
    #[error("the live credential history could not answer: {0}")]
    LiveHistory(String),
    #[error("the staged credential history has no stream revision")]
    MissingRevision,
}

impl From<StageStoreError> for StageError {
    fn from(error: StageStoreError) -> Self {
        match error {
            StageStoreError::Conflict => Self::Conflict,
            StageStoreError::Command(command) => command.into(),
            StageStoreError::InvalidStreamId(message)
            | StageStoreError::Read(message)
            | StageStoreError::Append(message)
            | StageStoreError::Decode(message)
            | StageStoreError::Evolve(message)
            | StageStoreError::LiveHistory(message) => Self::Unavailable(message),
            StageStoreError::UnsupportedEvent | StageStoreError::ScopeMismatch | StageStoreError::MissingRevision => {
                Self::Unavailable(error.to_string())
            }
        }
    }
}
