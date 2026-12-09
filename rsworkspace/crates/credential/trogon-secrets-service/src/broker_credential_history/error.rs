/// Why a stored credential event cannot be folded into its history.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CredentialHistoryEvolveError {
    #[error("the credential history has no genesis event")]
    MissingGenesis,
    #[error("the credential history already has a genesis event")]
    AlreadyStarted,
    #[error("the credential event is missing its payload")]
    MissingEvent,
    #[error("the credential event is missing a required field")]
    MissingField,
    #[error("the credential event belongs to another SecretRef or resource parent")]
    ScopeMismatch,
    #[error("the credential event is not valid in the current state")]
    InvalidTransition,
    #[error("the credential event is outside live credential history")]
    UnsupportedEvent,
    #[error("the credential event carries an invalid value: {0}")]
    Invalid(String),
}

/// Why a credential history command cannot be decided.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CredentialHistoryCommandError {
    #[error("the credential history does not exist")]
    Missing,
    #[error("the credential history already exists")]
    AlreadyExists,
    #[error("the credential command is missing a required field")]
    MissingField,
    #[error("the credential command belongs to another SecretRef or resource parent")]
    ScopeMismatch,
    #[error("the credential is not an active live OAuth token set")]
    NotActive,
    #[error("the credential is in a terminal lifecycle state")]
    Terminal,
    #[error("a refresh is already unsettled")]
    RefreshPending,
    #[error("the refresh sender is still within its authoritative lifetime")]
    SenderActive,
    #[error("the refresh operation does not match the unsettled operation")]
    OperationMismatch,
    #[error("the refresh fence is not greater than the recorded fence")]
    StaleFence,
    #[error("the expected bundle generation does not match the committed generation")]
    GenerationMismatch,
    #[error("the replacement bundle does not reference the successor store version")]
    VersionMismatch,
    #[error("the refresh command was already applied")]
    AlreadyApplied,
    #[error("the candidate authority is wider than the committed authority")]
    AuthorityWidened,
    #[error("the credential command carries an invalid value: {0}")]
    Invalid(String),
}

/// Why the credential history store could not answer.
#[derive(Debug, thiserror::Error)]
pub enum CredentialHistoryStoreError {
    #[error("the credential history stream id is invalid: {0}")]
    InvalidStreamId(String),
    #[error("the credential history subject is invalid: {0}")]
    Subject(#[from] async_nats::SubjectError),
    #[error("the credential history subject scope is invalid: {0}")]
    Scope(#[from] trogon_decider_nats::SubjectScopeError),
    #[error("could not read the credential history stream position: {0}")]
    Position(#[from] trogon_decider_nats::StreamStoreError),
    #[error("could not read the credential history: {0}")]
    Read(String),
    #[error("could not append the credential history: {0}")]
    Append(String),
    #[error("could not decode the credential history: {0}")]
    Decode(String),
    #[error("could not fold the credential history: {0}")]
    Evolve(String),
    #[error("the credential history contains an unknown event")]
    UnsupportedEvent,
    #[error("the credential history belongs to another SecretRef or resource parent")]
    ScopeMismatch,
    #[error("the credential history is not protected: {0}")]
    Unprotected(#[from] trogon_decider_nats::ProtectedHistoryError),
    #[error("could not provision the credential history stream: {0}")]
    Stream(#[from] trogon_decider_nats::EnsureStreamError),
    #[error("could not provision the credential history snapshot bucket: {0}")]
    Bucket(#[from] trogon_decider_nats::EnsureBucketError),
    #[error("the credential history command was rejected: {0}")]
    Command(#[from] CredentialHistoryCommandError),
}

/// Why the refresh journal could not durably record a refresh transition.
#[derive(Debug, thiserror::Error)]
pub enum CredentialJournalError {
    #[error("the refresh journal request is invalid: {0}")]
    Invalid(String),
    #[error("the credential history is unavailable: {0}")]
    Store(#[from] CredentialHistoryStoreError),
    #[error("the credential history command was rejected: {0}")]
    Command(#[from] CredentialHistoryCommandError),
    #[error("the durable refresh command identity could not be derived")]
    CommandIdentity,
    /// A recorded dispatch is recoverable through status only.
    #[error("the refresh operation has already been dispatched")]
    DispatchAlreadyRecorded,
    #[error("the recorded refresh commit differs from this settlement")]
    CommitIntentConflict,
    #[error("the recorded refresh event could not be decoded")]
    DecodeRefreshEvent(#[source] buffa::DecodeError),
    #[error("the credential history has no stream revision")]
    MissingRevision,
}
