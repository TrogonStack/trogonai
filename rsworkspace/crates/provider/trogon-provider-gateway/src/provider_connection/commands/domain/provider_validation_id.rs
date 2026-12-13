use std::fmt;

use trogonai_proto::model_access::provider_connections::v1alpha1;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderValidationId(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderValidationIdError {
    #[error("provider validation id must not be empty")]
    Empty,
}

impl ProviderValidationId {
    pub fn parse(value: impl Into<String>) -> Result<Self, ProviderValidationIdError> {
        let value = value.into();
        if value.is_empty() {
            return Err(ProviderValidationIdError::Empty);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProviderValidationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&v1alpha1::ProviderValidationRef> for ProviderValidationId {
    type Error = ProviderValidationIdError;

    fn try_from(value: &v1alpha1::ProviderValidationRef) -> Result<Self, Self::Error> {
        Self::parse(value.validation_id.clone())
    }
}

impl From<&ProviderValidationId> for v1alpha1::ProviderValidationRef {
    fn from(value: &ProviderValidationId) -> Self {
        Self {
            validation_id: value.as_str().to_owned(),
        }
    }
}
