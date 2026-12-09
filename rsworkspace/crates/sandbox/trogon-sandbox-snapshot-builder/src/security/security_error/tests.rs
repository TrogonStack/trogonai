use trogon_sandbox_cosign::CosignError;
use trogon_sandbox_oci::OciError;

use super::SecurityError;

#[test]
fn a_registry_response_or_signing_failure_is_not_retried() {
    assert!(!SecurityError::Oci(OciError::RegistryRejected("HTTP 400: bad".into())).is_transient());
    assert!(!SecurityError::Oci(OciError::Config("no registry".into())).is_transient());
    assert!(!SecurityError::Cosign(CosignError::Registry("push cosign manifest: reset".into())).is_transient());
    assert!(!SecurityError::Cosign(CosignError::SignFailed("cosign sign exited".into())).is_transient());
}
