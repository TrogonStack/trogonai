use std::sync::Arc;

/// The package from a protobuf service descriptor. The subject length and
/// token limits apply only after a method's complete address is known.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProtobufPackage(Arc<str>);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a protobuf package must contain dot-separated identifiers")]
pub struct ProtobufPackageError;

impl ProtobufPackage {
    pub fn new(package: &str) -> Result<Self, ProtobufPackageError> {
        for segment in package.split('.') {
            let mut bytes = segment.bytes();
            if !matches!(bytes.next(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'_'))
                || !bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                return Err(ProtobufPackageError);
            }
        }
        Ok(Self(package.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ProtobufPackage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
