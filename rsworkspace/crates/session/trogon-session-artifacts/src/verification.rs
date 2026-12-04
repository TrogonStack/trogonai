use buffa::EnumValue;
use trogonai_proto::session_contracts::trogonai::session::sessions::artifacts::v1alpha1::VerificationRequirement;

/// Whether the caller is willing to receive bytes it cannot check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verification {
    Required,
    NotRequired,
}

impl Verification {
    /// Unset means required, and so does a value this build does not know: a caller is never
    /// handed unchecked bytes because of a field it did not set or a value it did not expect.
    pub fn from_wire(value: Option<EnumValue<VerificationRequirement>>) -> Self {
        match value {
            Some(EnumValue::Known(VerificationRequirement::VERIFICATION_REQUIREMENT_NOT_REQUIRED)) => Self::NotRequired,
            _ => Self::Required,
        }
    }
}
