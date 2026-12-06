/// A guest component pulled from a registry, with the digest of the manifest it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedGuest {
    pub bytes: Vec<u8>,
    /// The manifest digest, for logs and for telling two pulls of one tag apart.
    pub digest: String,
}
