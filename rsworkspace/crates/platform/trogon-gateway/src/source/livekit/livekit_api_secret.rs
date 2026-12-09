use std::fmt;

use trogon_std::{EmptySecretError, SecretString};

#[derive(Clone)]
pub struct LiveKitApiSecret(SecretString);

impl LiveKitApiSecret {
    pub fn new(s: impl AsRef<str>) -> Result<Self, EmptySecretError> {
        SecretString::new(s).map(Self)
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for LiveKitApiSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LiveKitApiSecret(****)")
    }
}

#[cfg(test)]
mod tests;
