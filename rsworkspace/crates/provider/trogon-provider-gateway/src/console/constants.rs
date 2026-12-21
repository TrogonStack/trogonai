use std::time::Duration;

pub(super) const MAX_DOCUMENT_BYTES: usize = 256 * 1024;
pub(super) const MAX_ISSUANCE_AGE: Duration = Duration::from_secs(300);
pub(super) const SESSION_HEADER: &str = "trogonai-session";

pub(super) const CREDENTIAL_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderCredentialService";
pub(super) const REGISTRATION_RPC: &str =
    "trogonai.model_access.provider_management.v1alpha1.ProviderRegistrationService";
pub(super) const VALIDATION_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderValidationService";
pub(super) const ACTIVATION_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderActivationService";
pub(super) const REVOCATION_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderRevocationService";
pub(super) const STATUS_RPC: &str =
    "trogonai.model_access.provider_management.v1alpha1.ProviderConnectionStatusService";
pub(super) const ENROLLMENT_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderEnrollmentService";
pub(super) const ENROLLMENT_METHOD: &str = "EnrollApprovedCredential";
pub(super) const SESSION_RPC: &str = "trogonai.model_access.provider_management.v1alpha1.ProviderSessionService";
pub(super) const SESSION_METHOD: &str = "RunSessionTurn";
pub(super) const SESSION_SUBJECT: &str = "ProviderSessionService.RunSessionTurn";
pub(super) const SESSION_TIMEOUT: Duration = Duration::from_secs(70);
pub(super) const MAX_SESSION_REPLY_BYTES: usize = 68 * 1024;
