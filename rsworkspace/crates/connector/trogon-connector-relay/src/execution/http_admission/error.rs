use super::ContextDecoderError;
use super::attested_key::AttestedKeyError;
use super::resolver::HttpGrantError;

/// Why an inbound HTTP request proof was refused.
///
/// The variants mirror the published relay-signature conformance reasons so
/// the same artifact can exercise the production verifier.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum HttpProofError {
    #[error("HTTP header format is invalid")]
    HeaderFormat,
    #[error("required HTTP header is missing: {0}")]
    MissingHeader(&'static str),
    #[error("HTTP header is duplicated: {0}")]
    DuplicateHeader(String),
    #[error("Signature-Input is not in the connection profile shape")]
    SignatureInputFormat,
    #[error("Signature is not in the connection profile shape")]
    SignatureFormat,
    #[error("a forwarded or required component is not covered by the signature")]
    UnsignedComponent,
    #[error("the signature algorithm is not ed25519")]
    AlgorithmRejected,
    #[error("the signature key id is not the attested confirmation key")]
    KeyIdMismatch,
    #[error("the proof was created in the future")]
    ProofFuture,
    #[error("the proof is expired")]
    ProofExpired,
    #[error("the proof lifetime is outside the bounded window")]
    ProofLifetime,
    #[error("the proof outlives the grant")]
    GrantExpiry,
    #[error("the HTTP message signature did not verify")]
    SignatureInvalid,
    #[error("Content-Digest is not a sha-256 RFC 9530 value")]
    ContentDigestFormat,
    #[error("Content-Digest does not match the request content")]
    BodyDigestMismatch,
    #[error("the connection context is not canonical base64url protobuf")]
    ContextFormat,
    #[error("the connection context exceeds 4 KiB")]
    ContextTooLarge,
    #[error("the connection context has an unknown field")]
    ContextUnknownField,
    #[error("the connection context repeats a singular field")]
    ContextDuplicateField,
    #[error("the connection context uses the wrong wire type")]
    ContextWireType,
    #[error("the connection context is truncated")]
    ContextTruncated,
    #[error("the connection context is missing a required field")]
    ContextMissingField,
    #[error("the connection context contains an invalid string")]
    ContextString,
    #[error("the connection context names another grant or binding")]
    GrantBindingMismatch,
    #[error("the signature nonce is not the invocation id")]
    NonceMismatch,
    #[error("the request violates the finite buffered HTTPS profile")]
    TransportProfileRejected,
    #[error("the HTTP method is not supported by the relay profile")]
    UnsupportedMethod,
    #[error("the request target is not the binding's relay route")]
    InvalidTargetUri,
    #[error("the attested confirmation key is invalid")]
    AttestedKey(#[from] AttestedKeyError),
    #[error("the grant named by the request context is not usable")]
    Grant(#[from] HttpGrantError),
}

impl HttpProofError {
    /// The reason name used by `connector-relay-signatures-v1.json`.
    #[must_use]
    pub const fn conformance_reason(&self) -> &'static str {
        match self {
            Self::HeaderFormat | Self::MissingHeader(_) | Self::DuplicateHeader(_) => "HEADER_FORMAT",
            Self::SignatureInputFormat => "SIGNATURE_INPUT_FORMAT",
            Self::SignatureFormat => "SIGNATURE_FORMAT",
            Self::UnsignedComponent => "UNSIGNED_COMPONENT",
            Self::AlgorithmRejected => "ALGORITHM_REJECTED",
            Self::KeyIdMismatch => "KEY_ID_MISMATCH",
            Self::ProofFuture => "PROOF_FUTURE",
            Self::ProofExpired => "PROOF_EXPIRED",
            Self::ProofLifetime => "PROOF_LIFETIME",
            Self::GrantExpiry => "GRANT_EXPIRY",
            Self::SignatureInvalid => "SIGNATURE_INVALID",
            Self::ContentDigestFormat => "CONTENT_DIGEST_FORMAT",
            Self::BodyDigestMismatch => "BODY_DIGEST_MISMATCH",
            Self::ContextFormat => "CONTEXT_FORMAT",
            Self::ContextTooLarge => "CONTEXT_TOO_LARGE",
            Self::ContextUnknownField => "CONTEXT_UNKNOWN_FIELD",
            Self::ContextDuplicateField => "CONTEXT_DUPLICATE_FIELD",
            Self::ContextWireType => "CONTEXT_WIRE_TYPE",
            Self::ContextTruncated => "CONTEXT_TRUNCATED",
            Self::ContextMissingField => "CONTEXT_MISSING_FIELD",
            Self::ContextString => "CONTEXT_STRING",
            Self::GrantBindingMismatch => "GRANT_BINDING_MISMATCH",
            Self::NonceMismatch => "NONCE_MISMATCH",
            Self::TransportProfileRejected => "TRANSPORT_PROFILE_REJECTED",
            Self::Grant(HttpGrantError::BindingMismatch) => "GRANT_BINDING_MISMATCH",
            Self::UnsupportedMethod | Self::InvalidTargetUri | Self::AttestedKey(_) | Self::Grant(_) => {
                "PROFILE_REJECTED"
            }
        }
    }
}

/// Failure to construct the admission boundary from service-owned state.
#[derive(Debug, thiserror::Error)]
pub enum HttpAdmissionSetupError {
    #[error("tenant is required")]
    MissingTenant,
    #[error("grant expiry is invalid")]
    InvalidGrantExpiry,
    #[error("attested confirmation key is invalid")]
    AttestedKey(#[from] AttestedKeyError),
    #[error("proxy context decoder is invalid")]
    Context(#[from] ContextDecoderError),
}

/// Failure to admit one signed HTTP invocation.
#[derive(Debug, thiserror::Error)]
pub enum HttpAdmissionFailureError<E>
where
    E: std::error::Error + 'static,
{
    #[error("request proof was rejected")]
    Proof(#[from] HttpProofError),
    #[error("invocation owner fence is invalid")]
    InvalidOwnerFence,
    #[error("invocation identity is invalid")]
    InvalidInvocation,
    #[error("invocation was already consumed: {0:?}")]
    Replay(super::ReplayStatus),
    #[error("relay journal failed")]
    Journal(#[source] E),
}

pub use HttpAdmissionFailureError as HttpAdmissionFailure;
