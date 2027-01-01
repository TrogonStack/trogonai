use trogonai_model_access_proto::provider_connections::v1alpha1;

use super::{
    CredentialBindingId, ProviderConnectionId, ProviderSubject, ProviderValidationId, ProviderValidationIdError,
    Sha256Digest,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderValidationEvidence {
    pub connection_id: ProviderConnectionId,
    pub binding_id: CredentialBindingId,
    pub configuration_digest: Sha256Digest,
    pub binding_configuration_digest: Sha256Digest,
    pub provider_subject: Option<ProviderSubject>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedProviderValidationReceipt {
    pub validation_id: String,
    pub evidence: ProviderValidationEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedProviderValidation {
    validation_id: ProviderValidationId,
    evidence: ProviderValidationEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderValidationEvidenceError {
    #[error("validation evidence is for another connection")]
    ConnectionMismatch,
    #[error("provider validation id is invalid: {0}")]
    InvalidValidationId(#[from] ProviderValidationIdError),
}

impl VerifiedProviderValidation {
    /// Creates the typed evidence statement consumed by activation.
    ///
    /// Dispatch must authenticate the caller and resolve the trusted immutable
    /// receipt before calling this. This constructor deliberately does not
    /// accept a bare `ProviderValidationRef`: a reference alone is not proof.
    pub fn from_trusted_receipt(
        receipt: TrustedProviderValidationReceipt,
    ) -> Result<Self, ProviderValidationEvidenceError> {
        let validation_id = ProviderValidationId::parse(receipt.validation_id)?;
        Ok(Self {
            validation_id,
            evidence: receipt.evidence,
        })
    }

    pub fn validation_id(&self) -> &ProviderValidationId {
        &self.validation_id
    }

    pub fn evidence(&self) -> &ProviderValidationEvidence {
        &self.evidence
    }

    pub fn to_validation_ref(&self) -> v1alpha1::ProviderValidationRef {
        (&self.validation_id).into()
    }
}
