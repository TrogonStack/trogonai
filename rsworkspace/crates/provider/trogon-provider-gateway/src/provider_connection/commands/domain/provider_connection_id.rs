use std::fmt;

use trogonai_proto::model_access::provider_connections::v1alpha1;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderConnectionId(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderConnectionIdError {
    #[error("provider connection id must not be empty")]
    Empty,
}

impl ProviderConnectionId {
    pub fn parse(value: impl Into<String>) -> Result<Self, ProviderConnectionIdError> {
        let value = value.into();
        if value.is_empty() {
            return Err(ProviderConnectionIdError::Empty);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProviderConnectionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&v1alpha1::ProviderConnectionId> for ProviderConnectionId {
    type Error = ProviderConnectionIdError;

    fn try_from(value: &v1alpha1::ProviderConnectionId) -> Result<Self, Self::Error> {
        Self::parse(value.value.clone())
    }
}

impl From<&ProviderConnectionId> for v1alpha1::ProviderConnectionId {
    fn from(value: &ProviderConnectionId) -> Self {
        Self {
            value: value.as_str().to_owned(),
        }
    }
}
