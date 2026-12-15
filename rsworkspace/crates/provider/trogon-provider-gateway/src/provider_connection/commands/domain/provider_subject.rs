use std::fmt;

use trogonai_proto::model_access::provider_connections::v1alpha1;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderSubject(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderSubjectError {
    #[error("provider subject must not be empty")]
    Empty,
}

impl ProviderSubject {
    pub fn parse(value: impl Into<String>) -> Result<Self, ProviderSubjectError> {
        let value = value.into();
        if value.is_empty() {
            return Err(ProviderSubjectError::Empty);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProviderSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&v1alpha1::ProviderSubjectFingerprint> for ProviderSubject {
    type Error = ProviderSubjectError;

    fn try_from(value: &v1alpha1::ProviderSubjectFingerprint) -> Result<Self, Self::Error> {
        Self::parse(value.value.clone())
    }
}

impl From<&ProviderSubject> for v1alpha1::ProviderSubjectFingerprint {
    fn from(value: &ProviderSubject) -> Self {
        Self {
            value: value.as_str().to_owned(),
        }
    }
}
