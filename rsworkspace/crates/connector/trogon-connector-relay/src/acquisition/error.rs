use grpc_nats_micro::status_codec::ReplyError;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::Digest;
use trogonai_credential_broker_proto::v1alpha1::AcquisitionRef;

#[derive(Debug, thiserror::Error)]
pub enum AcquisitionClientError<E>
where
    E: std::error::Error + 'static,
{
    #[error("failed to encode the broker request")]
    Encode(#[source] grpc_nats_micro::content_type::EncodeError),
    #[error("broker request timed out")]
    Timeout,
    #[error("broker transport failed")]
    Transport(#[source] E),
    #[error("broker reply could not be decoded")]
    Reply(#[source] ReplyError),
    #[error("broker response did not carry a result")]
    MissingResult,
    #[error("broker status names a different acquisition")]
    StatusAcquisitionMismatch,
    #[error("broker request does not identify an acquisition")]
    ExpectedAcquisition(#[from] ExpectedAcquisitionError),
    #[error("sealed credential reply was rejected")]
    SealedCredential(#[from] SealedCredentialError),
}

impl<E> From<grpc_nats_micro::client::RequestError<E>> for AcquisitionClientError<E>
where
    E: std::error::Error + 'static,
{
    fn from(error: grpc_nats_micro::client::RequestError<E>) -> Self {
        match error {
            grpc_nats_micro::client::RequestError::Encode(error) => Self::Encode(error),
            grpc_nats_micro::client::RequestError::Timeout { .. } => Self::Timeout,
            grpc_nats_micro::client::RequestError::Transport { error, .. } => Self::Transport(error),
            grpc_nats_micro::client::RequestError::Reply(error) => Self::Reply(error),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ExpectedAcquisitionError {
    #[error("credential use is missing")]
    MissingUse,
    #[error("credential use is missing its grant reference")]
    MissingGrant,
    #[error("invocation id is missing")]
    MissingInvocation,
    #[error("grant reference is missing its Session project")]
    MissingProject,
    #[error("acquisition reference is missing")]
    MissingAcquisitionRef,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SealedCredentialError {
    #[error("sealed credential is empty or outside the wire bound")]
    InvalidSealedLength,
    #[error("sealed credential was not sealed to this executor by the pinned broker")]
    NotOpened,
    #[error("opened credential reply is malformed")]
    MalformedReply,
    #[error("credential reply does not match the original request")]
    RequestDigestMismatch,
    #[error("credential reply does not match the expected acquisition")]
    AcquisitionMismatch,
    #[error("credential reply is missing access metadata")]
    MissingAccessMetadata,
    #[error("credential reply has an invalid credential generation")]
    InvalidGeneration,
    #[error("credential reply has no usable credential")]
    MissingCredential,
    #[error("credential reply is not valid at the current time")]
    NotValid,
    #[error("credential reply carries an unsupported credential shape")]
    UnsupportedCredential,
}

pub(crate) fn require_digest(actual: &Digest, expected: &Digest) -> Result<(), SealedCredentialError> {
    if actual == expected {
        Ok(())
    } else {
        Err(SealedCredentialError::RequestDigestMismatch)
    }
}

pub(crate) fn require_acquisition(
    actual: &AcquisitionRef,
    expected: &AcquisitionRef,
) -> Result<(), SealedCredentialError> {
    if actual == expected {
        Ok(())
    } else {
        Err(SealedCredentialError::AcquisitionMismatch)
    }
}
