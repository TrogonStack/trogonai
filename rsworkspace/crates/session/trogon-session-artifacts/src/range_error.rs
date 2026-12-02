use trogonai_proto::session_contracts::trogonai::session::sessions::artifacts::v1alpha1::{
    ArtifactError, ArtifactErrorCode,
};

/// Why a range read cannot be served. Each maps to one `ArtifactErrorCode`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RangeError {
    #[error("the requested length is zero")]
    ZeroLength,
    #[error("offset {offset} is past the end of the artifact, which has {size_bytes} bytes")]
    PastEnd { offset: u64, size_bytes: u64 },
    #[error("verification was required and the artifact has no chunk manifest")]
    VerificationUnavailable,
    #[error("the requested length {requested} exceeds the maximum of {max} bytes per response")]
    TooLarge { requested: u64, max: u64 },
    #[error(
        "a verified read serves whole chunks of {chunk_size} bytes, which exceed the maximum of {max} bytes per response"
    )]
    ChunkExceedsCap { chunk_size: u64, max: u64 },
}

impl RangeError {
    pub fn code(&self) -> ArtifactErrorCode {
        match self {
            Self::ZeroLength | Self::PastEnd { .. } => ArtifactErrorCode::ARTIFACT_ERROR_CODE_RANGE_NOT_SATISFIABLE,
            Self::VerificationUnavailable => ArtifactErrorCode::ARTIFACT_ERROR_CODE_VERIFICATION_UNAVAILABLE,
            Self::TooLarge { .. } | Self::ChunkExceedsCap { .. } => {
                ArtifactErrorCode::ARTIFACT_ERROR_CODE_RANGE_TOO_LARGE
            }
        }
    }

    pub fn to_wire(&self) -> ArtifactError {
        ArtifactError {
            code: self.code().into(),
            message: self.to_string(),
        }
    }
}
