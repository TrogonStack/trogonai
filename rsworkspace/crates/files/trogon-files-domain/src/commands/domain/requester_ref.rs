use std::fmt;

use trogonai_proto::files::types_v1alpha1 as types;

use super::text::{TextFieldError, bounded_text};
use crate::constants::REQUESTER_REF_MAX_LEN;

/// An opaque reference to whoever asked for an import. Files compares it for
/// equality only; Board fills it from its own attachment records (ADR#0108,
/// section 5).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequesterRef(String);

impl RequesterRef {
    pub fn new(value: impl Into<String>) -> Result<Self, TextFieldError> {
        bounded_text("requester_ref", value, REQUESTER_REF_MAX_LEN).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn to_proto(&self) -> types::RequesterRef {
        types::RequesterRef { value: self.0.clone() }
    }

    /// Whether `proto` names this same requester.
    pub fn matches(&self, proto: &types::RequesterRef) -> bool {
        proto.value == self.0
    }
}

impl TryFrom<&types::RequesterRef> for RequesterRef {
    type Error = TextFieldError;

    fn try_from(value: &types::RequesterRef) -> Result<Self, Self::Error> {
        Self::new(value.value.clone())
    }
}

impl fmt::Display for RequesterRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
