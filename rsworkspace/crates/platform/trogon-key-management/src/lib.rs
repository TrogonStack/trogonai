//! Provider-neutral envelope-wrapping and JWS-signing values. Provider authentication and service admission belong to their owners.

pub mod constants;

mod key_ref;
pub use key_ref::{KeyRef, KeyRefError};
mod tenant_id;
pub use tenant_id::{TenantId, TenantIdError};
mod resource_type_id;
pub use resource_type_id::{ResourceTypeId, ResourceTypeIdError};
mod resource_id;
pub use resource_id::{ResourceId, ResourceIdError};
mod key_purpose;
pub use key_purpose::{KeyPurpose, KeyPurposeError};
mod binding_version;
pub use binding_version::{BindingVersion, BindingVersionError};
mod material_suite;
pub use material_suite::{MaterialSuite, MaterialSuiteError};
mod authenticated_binding;
pub use authenticated_binding::AuthenticatedBinding;
mod wrapped_dek;
pub use wrapped_dek::{WrappedDek, WrappedDekError};
mod dek;
pub use dek::{Dek, DekError};

mod key_usage;
pub use key_usage::KeyUsage;
mod key_state;
pub use key_state::KeyState;
mod key_admission;
pub use key_admission::KeyAdmission;
mod key_backend_lifecycle;
pub use key_backend_lifecycle::KeyBackendLifecycle;
mod key_capability;
pub use key_capability::KeyCapability;
mod key_binding;
pub use key_binding::KeyBinding;
mod key_admission_view;
pub use key_admission_view::{KeyAdmissionView, authorize_key_use};

mod key_use_denial_reason;
pub use key_use_denial_reason::KeyUseDenialReason;
mod key_operation_error;
pub use key_operation_error::KeyOperationError;
mod wrap_dek;
pub use wrap_dek::WrapDek;
mod unwrap_dek;
pub use unwrap_dek::UnwrapDek;

mod key_version;
pub use key_version::{KeyVersion, KeyVersionError};
mod jws_algorithm;
pub use jws_algorithm::JwsAlgorithm;
mod signing_input;
pub use signing_input::{SigningInput, SigningInputError};
mod jws_signature;
pub use jws_signature::{JwsSignature, JwsSignatureError};
mod verification_key;
pub use verification_key::VerificationKey;
mod sign_jws;
pub use sign_jws::SignJws;
mod read_verification_keys;
pub use read_verification_keys::ReadVerificationKeys;

#[cfg(feature = "test-support")]
pub mod test_support;
