/// The image reference a provider boots, as the engine spells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef(pub String);

impl ImageRef {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether `image` names a local image by its immutable content identity
/// (`sha256:` followed by 64 hex digits) rather than by a repository. No registry can
/// serve such a reference, so an engine that lacks it must fail instead of pulling:
/// the only thing a pull could fetch is a name that does not exist anywhere.
pub fn is_content_identity(image: &str) -> bool {
    let Some(hex) = image.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests;
