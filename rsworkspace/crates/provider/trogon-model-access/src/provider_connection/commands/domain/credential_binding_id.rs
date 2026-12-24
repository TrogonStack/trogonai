use std::fmt;

use trogonai_proto::model_access::provider_connections::v1alpha1;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CredentialBindingId(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CredentialBindingIdError {
    #[error("credential binding id must not be empty")]
    Empty,
}

impl CredentialBindingId {
    pub fn parse(value: impl Into<String>) -> Result<Self, CredentialBindingIdError> {
        let value = value.into();
        if value.is_empty() {
            return Err(CredentialBindingIdError::Empty);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CredentialBindingId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&v1alpha1::CredentialBindingId> for CredentialBindingId {
    type Error = CredentialBindingIdError;

    fn try_from(value: &v1alpha1::CredentialBindingId) -> Result<Self, Self::Error> {
        Self::parse(value.value.clone())
    }
}

impl From<&CredentialBindingId> for v1alpha1::CredentialBindingId {
    fn from(value: &CredentialBindingId) -> Self {
        Self {
            value: value.as_str().to_owned(),
        }
    }
}
