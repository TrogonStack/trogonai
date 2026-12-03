/// A pushed component image, addressed by digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedImage {
    pub(crate) reference: String,
    pub(crate) digest: String,
}

impl PublishedImage {
    /// An image at `reference` whose manifest digest is `digest`.
    pub fn new(reference: impl Into<String>, digest: impl Into<String>) -> Self {
        Self {
            reference: reference.into(),
            digest: digest.into(),
        }
    }

    /// `registry/repository:tag@sha256:...`, which a workload can pin to.
    pub fn reference(&self) -> &str {
        &self.reference
    }

    /// `sha256:...` of the manifest.
    pub fn digest(&self) -> &str {
        &self.digest
    }
}
